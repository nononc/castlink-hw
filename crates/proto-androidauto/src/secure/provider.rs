//! 握手所用的算法：把各种算法的实现接入 rustls 规定的接口。
//!
//! 只有转接盒与手机握手所需的部分：TLS 1.2；密钥交换采用 X25519 与 P-256 上的临时密钥；签名采用 RSA
//! （PKCS#1 v1.5 与 PSS，摘要为 SHA-256、SHA-384 或 SHA-512）；握手的消息以 ChaCha20-Poly1305、AES-128-GCM
//! 或 AES-256-GCM 加密。随机字节一律取自 [`super::drawn`]，不向操作系统索取。
//!
//! 握手完成之后，各条记录的加密与解密不经此处（见 [`super::record`]）：此处的加密只用于握手的最后几条消息。
//!
//! 参照 rustls-rustcrypto 写成，见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::marker::PhantomData;

use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::{Aes128Gcm, Aes256Gcm};
use chacha20poly1305::ChaCha20Poly1305;
use hmac::Mac;
use p256::elliptic_curve::Generate;
use rsa::pkcs1::{DecodeRsaPrivateKey, DecodeRsaPublicKey};
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{RandomizedSigner, SignatureEncoding, Verifier};
use rsa::{pkcs1v15, pss};
use rustls::crypto::cipher::{
    make_tls12_aad, AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, KeyBlockShape,
    MessageDecrypter, MessageEncrypter, Nonce, OutboundOpaqueMessage, OutboundPlainMessage,
    PrefixedPayload, Tls12AeadAlgorithm, UnsupportedOperationError,
};
use rustls::crypto::tls12::PrfUsingHmac;
use rustls::crypto::{
    self, hash, ActiveKeyExchange, CipherSuiteCommon, CryptoProvider, GetRandomFailed,
    KeyExchangeAlgorithm, KeyProvider, SecureRandom, SharedSecret, SupportedKxGroup,
    WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{
    alg_id, AlgorithmIdentifier, InvalidSignature, PrivateKeyDer, SignatureVerificationAlgorithm,
};
use rustls::sign::{Signer, SigningKey};
use rustls::{
    CipherSuite, ConnectionTrafficSecrets, Error, NamedGroup, PeerMisbehaved, SignatureAlgorithm,
    SignatureScheme, SupportedCipherSuite, Tls12CipherSuite,
};
use sha2::{Digest, Sha256, Sha384, Sha512};

use super::drawn::{self, Rng, Slot};

/// 握手完成之后各条记录的加密方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    ChaCha20Poly1305,
    Aes128Gcm,
    Aes256Gcm,
}

impl Suite {
    /// 全部加密方式，依默认的优先次序：没有硬件加速时 ChaCha20-Poly1305 比 AES-GCM 快数倍。
    pub const ALL: [Suite; 3] = [Suite::ChaCha20Poly1305, Suite::Aes128Gcm, Suite::Aes256Gcm];

    fn supported(self) -> SupportedCipherSuite {
        SupportedCipherSuite::Tls12(match self {
            Suite::ChaCha20Poly1305 => &CHACHA20_POLY1305,
            Suite::Aes128Gcm => &AES_128_GCM,
            Suite::Aes256Gcm => &AES_256_GCM,
        })
    }
}

/// 握手所用的全部算法。握手中提出或接受的加密方式是 `suites`，依优先的次序；为空时取 [`Suite::ALL`]。
pub(crate) fn provider(suites: &[Suite]) -> CryptoProvider {
    let suites = if suites.is_empty() {
        &Suite::ALL
    } else {
        suites
    };
    CryptoProvider {
        cipher_suites: suites.iter().map(|suite| suite.supported()).collect(),
        kx_groups: vec![&X25519, &P256],
        signature_verification_algorithms: ALGORITHMS,
        secure_random: &Drawn,
        key_provider: &Keys,
    }
}

/// 随机字节：取自正在进行的计算的种子。
#[derive(Debug)]
struct Drawn;

impl SecureRandom for Drawn {
    fn fill(&self, out: &mut [u8]) -> Result<(), GetRandomFailed> {
        if drawn::fill(out) {
            Ok(())
        } else {
            Err(GetRandomFailed)
        }
    }
}

fn no_random() -> Error {
    Error::FailedToGetRandomBytes
}

fn bad_share() -> Error {
    PeerMisbehaved::InvalidKeyShare.into()
}

/// X25519 上的密钥交换。
#[derive(Debug)]
struct X25519;

struct X25519Exchange {
    secret: x25519_dalek::StaticSecret,
    public: x25519_dalek::PublicKey,
}

impl SupportedKxGroup for X25519 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let mut secret = [0; 32];
        if !drawn::fill(&mut secret) {
            return Err(no_random());
        }
        let secret = x25519_dalek::StaticSecret::from(secret);
        let public = x25519_dalek::PublicKey::from(&secret);
        Ok(Box::new(X25519Exchange { secret, public }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

impl ActiveKeyExchange for X25519Exchange {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        let peer = <[u8; 32]>::try_from(peer).or(Err(bad_share()))?;
        let shared = self.secret.diffie_hellman(&peer.into());
        // 对端给出低阶的点时，共享的密钥与己方的密钥无关。
        if !shared.was_contributory() {
            return Err(bad_share());
        }
        Ok(SharedSecret::from(shared.as_bytes().as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        self.public.as_bytes()
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

/// P-256 上的密钥交换。
#[derive(Debug)]
struct P256;

struct P256Exchange {
    secret: p256::ecdh::EphemeralSecret,
    /// 未压缩的公钥。
    public: Box<[u8]>,
}

impl SupportedKxGroup for P256 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        if !drawn::ready() {
            return Err(no_random());
        }
        let secret = p256::ecdh::EphemeralSecret::generate_from_rng(&mut Rng(Slot));
        let public = secret.public_key().to_sec1_bytes();
        Ok(Box::new(P256Exchange { secret, public }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

impl ActiveKeyExchange for P256Exchange {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        let peer = p256::PublicKey::from_sec1_bytes(peer).or(Err(bad_share()))?;
        let shared = self.secret.diffie_hellman(&peer);
        Ok(SharedSecret::from(shared.raw_secret_bytes().as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.public
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::secp256r1
    }
}

/// 一种摘要，以及以它为基础的带密钥的摘要。
macro_rules! hashing {
    ($hash:ident, $context:ident, $keyed:ident, $key:ident, $digest:ty, $algorithm:expr) => {
        struct $hash;

        struct $context($digest);

        impl hash::Hash for $hash {
            fn start(&self) -> Box<dyn hash::Context> {
                Box::new($context(<$digest>::new()))
            }

            fn hash(&self, data: &[u8]) -> hash::Output {
                hash::Output::new(&<$digest>::digest(data))
            }

            fn output_len(&self) -> usize {
                <$digest as Digest>::output_size()
            }

            fn algorithm(&self) -> hash::HashAlgorithm {
                $algorithm
            }
        }

        impl hash::Context for $context {
            fn fork_finish(&self) -> hash::Output {
                hash::Output::new(&self.0.clone().finalize())
            }

            fn fork(&self) -> Box<dyn hash::Context> {
                Box::new($context(self.0.clone()))
            }

            fn finish(self: Box<Self>) -> hash::Output {
                hash::Output::new(&self.0.finalize())
            }

            fn update(&mut self, data: &[u8]) {
                self.0.update(data);
            }
        }

        struct $keyed;

        struct $key(hmac::Hmac<$digest>);

        impl crypto::hmac::Hmac for $keyed {
            fn with_key(&self, key: &[u8]) -> Box<dyn crypto::hmac::Key> {
                // 带密钥的摘要接受任意长度的密钥：此处不会失败。
                let keyed = hmac::Hmac::<$digest>::new_from_slice(key)
                    .unwrap_or_else(|_| hmac::Hmac::<$digest>::new(&Default::default()));
                Box::new($key(keyed))
            }

            fn hash_output_len(&self) -> usize {
                <$digest as Digest>::output_size()
            }
        }

        impl crypto::hmac::Key for $key {
            fn sign_concat(
                &self,
                first: &[u8],
                middle: &[&[u8]],
                last: &[u8],
            ) -> crypto::hmac::Tag {
                let mut keyed = self.0.clone();
                keyed.update(first);
                for part in middle {
                    keyed.update(part);
                }
                keyed.update(last);
                crypto::hmac::Tag::new(&keyed.finalize().into_bytes())
            }

            fn tag_len(&self) -> usize {
                <$digest as Digest>::output_size()
            }
        }
    };
}

hashing!(
    Hash256,
    Context256,
    Keyed256,
    Key256,
    Sha256,
    hash::HashAlgorithm::SHA256
);
hashing!(
    Hash384,
    Context384,
    Keyed384,
    Key384,
    Sha384,
    hash::HashAlgorithm::SHA384
);

/// 标签的长度。
const TAG: usize = 16;
/// AES-GCM 的随机数中在每条记录开头写明的部分的长度。
const EXPLICIT: usize = 8;

/// 密钥长度不符时充当加密与解密的一方：一概拒绝。密钥的长度由 [`Tls12AeadAlgorithm::key_block_shape`] 给出，
/// 此种情形不会出现。
struct Refusing;

impl MessageEncrypter for Refusing {
    fn encrypt(
        &mut self,
        _message: OutboundPlainMessage<'_>,
        _sequence: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        Err(Error::EncryptError)
    }

    fn encrypted_payload_len(&self, length: usize) -> usize {
        length
    }
}

impl MessageDecrypter for Refusing {
    fn decrypt<'a>(
        &mut self,
        _message: InboundOpaqueMessage<'a>,
        _sequence: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        Err(Error::DecryptError)
    }
}

/// AES-GCM：`C` 是密钥长度不同的两种之一。
struct Gcm<C>(PhantomData<fn() -> C>);

struct GcmEncrypter<C> {
    cipher: C,
    /// 随机数的底数：固定的 4 字节，其后是写明的 8 字节的底数。
    iv: Iv,
}

struct GcmDecrypter<C> {
    cipher: C,
    /// 随机数中固定的 4 字节。
    fixed: [u8; 4],
}

/// AES-GCM 的两种密钥长度各自的实现须具备的能力。
trait GcmCipher:
    AeadInOut<NonceSize = aes_gcm::aead::consts::U12, TagSize = aes_gcm::aead::consts::U16>
    + KeyInit
    + Send
    + Sync
    + 'static
{
    /// 握手完成之后取出的密钥。
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets;
}

impl GcmCipher for Aes128Gcm {
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets {
        ConnectionTrafficSecrets::Aes128Gcm { key, iv }
    }
}

impl GcmCipher for Aes256Gcm {
    fn secrets(key: AeadKey, iv: Iv) -> ConnectionTrafficSecrets {
        ConnectionTrafficSecrets::Aes256Gcm { key, iv }
    }
}

/// 固定的 4 字节与写明的 8 字节合成的随机数的底数。长度不符时没有。
fn gcm_iv(fixed: &[u8], explicit: &[u8]) -> Option<Iv> {
    let fixed = <[u8; 4]>::try_from(fixed).ok()?;
    let explicit = <[u8; EXPLICIT]>::try_from(explicit).ok()?;
    let [a, b, c, d] = fixed;
    let [e, f, g, h, i, j, k, l] = explicit;
    Some(Iv::new([a, b, c, d, e, f, g, h, i, j, k, l]))
}

impl<C: GcmCipher> Tls12AeadAlgorithm for Gcm<C> {
    fn encrypter(&self, key: AeadKey, iv: &[u8], extra: &[u8]) -> Box<dyn MessageEncrypter> {
        match (C::new_from_slice(key.as_ref()), gcm_iv(iv, extra)) {
            (Ok(cipher), Some(iv)) => Box::new(GcmEncrypter { cipher, iv }),
            _ => Box::new(Refusing),
        }
    }

    fn decrypter(&self, key: AeadKey, iv: &[u8]) -> Box<dyn MessageDecrypter> {
        match (C::new_from_slice(key.as_ref()), <[u8; 4]>::try_from(iv)) {
            (Ok(cipher), Ok(fixed)) => Box::new(GcmDecrypter { cipher, fixed }),
            _ => Box::new(Refusing),
        }
    }

    fn key_block_shape(&self) -> KeyBlockShape {
        KeyBlockShape {
            enc_key_len: C::key_size(),
            fixed_iv_len: 4,
            explicit_nonce_len: EXPLICIT,
        }
    }

    fn extract_keys(
        &self,
        key: AeadKey,
        iv: &[u8],
        explicit: &[u8],
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        let iv = gcm_iv(iv, explicit).ok_or(UnsupportedOperationError)?;
        Ok(C::secrets(key, iv))
    }
}

impl<C: GcmCipher> MessageEncrypter for GcmEncrypter<C> {
    fn encrypt(
        &mut self,
        message: OutboundPlainMessage<'_>,
        sequence: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        let length = message.payload.len();
        let mut payload = PrefixedPayload::with_capacity(self.encrypted_payload_len(length));
        let nonce = Nonce::new(&self.iv, sequence).0;
        let [_, _, _, _, explicit @ ..] = nonce;
        let associated = make_tls12_aad(sequence, message.typ, message.version, length);
        payload.extend_from_slice(&explicit);
        payload.extend_from_chunks(&message.payload);
        let body = payload
            .as_mut()
            .get_mut(EXPLICIT..)
            .ok_or(Error::EncryptError)?;
        let tag = self
            .cipher
            .encrypt_inout_detached(&nonce.into(), &associated, body.into())
            .or(Err(Error::EncryptError))?;
        payload.extend_from_slice(&tag);
        Ok(OutboundOpaqueMessage::new(
            message.typ,
            message.version,
            payload,
        ))
    }

    fn encrypted_payload_len(&self, length: usize) -> usize {
        EXPLICIT + length + TAG
    }
}

impl<C: GcmCipher> MessageDecrypter for GcmDecrypter<C> {
    fn decrypt<'a>(
        &mut self,
        mut message: InboundOpaqueMessage<'a>,
        sequence: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        let payload: &mut [u8] = &mut message.payload;
        let length = payload
            .len()
            .checked_sub(EXPLICIT + TAG)
            .ok_or(Error::DecryptError)?;
        let (explicit, rest) = payload.split_at_mut(EXPLICIT);
        let (body, tag) = rest.split_at_mut(length);
        let explicit = <[u8; EXPLICIT]>::try_from(&*explicit).or(Err(Error::DecryptError))?;
        let tag = <[u8; TAG]>::try_from(&*tag).or(Err(Error::DecryptError))?;
        let [a, b, c, d] = self.fixed;
        let [e, f, g, h, i, j, k, l] = explicit;
        let nonce = [a, b, c, d, e, f, g, h, i, j, k, l];
        let associated = make_tls12_aad(sequence, message.typ, message.version, length);
        self.cipher
            .decrypt_inout_detached(&nonce.into(), &associated, body.into(), &tag.into())
            .or(Err(Error::DecryptError))?;
        Ok(message.into_plain_message_range(EXPLICIT..EXPLICIT + length))
    }
}

/// ChaCha20-Poly1305。
struct ChaCha;

struct ChaChaCipher {
    cipher: ChaCha20Poly1305,
    iv: Iv,
}

impl ChaChaCipher {
    fn new(key: &AeadKey, iv: &[u8]) -> Option<ChaChaCipher> {
        let cipher = ChaCha20Poly1305::new_from_slice(key.as_ref()).ok()?;
        let iv = Iv::new(<[u8; 12]>::try_from(iv).ok()?);
        Some(ChaChaCipher { cipher, iv })
    }
}

impl Tls12AeadAlgorithm for ChaCha {
    fn encrypter(&self, key: AeadKey, iv: &[u8], _extra: &[u8]) -> Box<dyn MessageEncrypter> {
        match ChaChaCipher::new(&key, iv) {
            Some(cipher) => Box::new(cipher),
            None => Box::new(Refusing),
        }
    }

    fn decrypter(&self, key: AeadKey, iv: &[u8]) -> Box<dyn MessageDecrypter> {
        match ChaChaCipher::new(&key, iv) {
            Some(cipher) => Box::new(cipher),
            None => Box::new(Refusing),
        }
    }

    fn key_block_shape(&self) -> KeyBlockShape {
        KeyBlockShape {
            enc_key_len: 32,
            fixed_iv_len: 12,
            explicit_nonce_len: 0,
        }
    }

    fn extract_keys(
        &self,
        key: AeadKey,
        iv: &[u8],
        _explicit: &[u8],
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        let iv = <[u8; 12]>::try_from(iv).or(Err(UnsupportedOperationError))?;
        Ok(ConnectionTrafficSecrets::Chacha20Poly1305 {
            key,
            iv: Iv::new(iv),
        })
    }
}

impl MessageEncrypter for ChaChaCipher {
    fn encrypt(
        &mut self,
        message: OutboundPlainMessage<'_>,
        sequence: u64,
    ) -> Result<OutboundOpaqueMessage, Error> {
        let length = message.payload.len();
        let mut payload = PrefixedPayload::with_capacity(self.encrypted_payload_len(length));
        let nonce = Nonce::new(&self.iv, sequence).0;
        let associated = make_tls12_aad(sequence, message.typ, message.version, length);
        payload.extend_from_chunks(&message.payload);
        let tag = self
            .cipher
            .encrypt_inout_detached(&nonce.into(), &associated, payload.as_mut().into())
            .or(Err(Error::EncryptError))?;
        payload.extend_from_slice(&tag);
        Ok(OutboundOpaqueMessage::new(
            message.typ,
            message.version,
            payload,
        ))
    }

    fn encrypted_payload_len(&self, length: usize) -> usize {
        length + TAG
    }
}

impl MessageDecrypter for ChaChaCipher {
    fn decrypt<'a>(
        &mut self,
        mut message: InboundOpaqueMessage<'a>,
        sequence: u64,
    ) -> Result<InboundPlainMessage<'a>, Error> {
        let payload: &mut [u8] = &mut message.payload;
        let length = payload.len().checked_sub(TAG).ok_or(Error::DecryptError)?;
        let (body, tag) = payload.split_at_mut(length);
        let tag = <[u8; TAG]>::try_from(&*tag).or(Err(Error::DecryptError))?;
        let nonce = Nonce::new(&self.iv, sequence).0;
        let associated = make_tls12_aad(sequence, message.typ, message.version, length);
        self.cipher
            .decrypt_inout_detached(&nonce.into(), &associated, body.into(), &tag.into())
            .or(Err(Error::DecryptError))?;
        Ok(message.into_plain_message_range(0..length))
    }
}

static CHACHA20_POLY1305: Tls12CipherSuite = Tls12CipherSuite {
    common: CipherSuiteCommon {
        suite: CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
        hash_provider: &Hash256,
        confidentiality_limit: u64::MAX,
    },
    kx: KeyExchangeAlgorithm::ECDHE,
    sign: &SCHEMES,
    aead_alg: &ChaCha,
    prf_provider: &PrfUsingHmac(&Keyed256),
};

static AES_128_GCM: Tls12CipherSuite = Tls12CipherSuite {
    common: CipherSuiteCommon {
        suite: CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
        hash_provider: &Hash256,
        confidentiality_limit: u64::MAX,
    },
    kx: KeyExchangeAlgorithm::ECDHE,
    sign: &SCHEMES,
    aead_alg: &Gcm::<Aes128Gcm>(PhantomData),
    prf_provider: &PrfUsingHmac(&Keyed256),
};

static AES_256_GCM: Tls12CipherSuite = Tls12CipherSuite {
    common: CipherSuiteCommon {
        suite: CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
        hash_provider: &Hash384,
        confidentiality_limit: u64::MAX,
    },
    kx: KeyExchangeAlgorithm::ECDHE,
    sign: &SCHEMES,
    aead_alg: &Gcm::<Aes256Gcm>(PhantomData),
    prf_provider: &PrfUsingHmac(&Keyed384),
};

/// RSA 的私钥：以它签名。
#[derive(Debug)]
pub(crate) struct RsaKey(rsa::PrivateKey);

impl RsaKey {
    /// 读取 PKCS#8 或 PKCS#1 写法的私钥。
    pub(crate) fn read(der: &[u8]) -> Option<RsaKey> {
        let key = rsa::PrivateKey::from_pkcs8_der(der).ok();
        let key = key.or_else(|| rsa::PrivateKey::from_pkcs1_der(der).ok());
        key.map(RsaKey)
    }
}

impl SigningKey for RsaKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        let offered = |(scheme, _): &(SignatureScheme, Sign)| offered.contains(scheme);
        let (scheme, sign) = SIGNING.into_iter().find(offered)?;
        Some(Box::new(RsaSigner {
            key: self.0.clone(),
            scheme,
            sign,
        }))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::RSA
    }
}

/// 以私钥为一段消息签名的做法。
type Sign = fn(rsa::PrivateKey, &[u8]) -> Result<Vec<u8>, Error>;

/// 以 `key` 为 `message` 签名。签名所用的随机字节取自正在进行的计算。
fn sign<S: SignatureEncoding>(
    key: impl RandomizedSigner<S>,
    message: &[u8],
) -> Result<Vec<u8>, Error> {
    let signed = key.try_sign_with_rng(&mut Rng(Slot), message);
    let signed = signed.map(|signature| signature.to_vec());
    signed.or(Err(Error::General("签名失败".into())))
}

#[derive(Debug)]
struct RsaSigner {
    key: rsa::PrivateKey,
    scheme: SignatureScheme,
    sign: Sign,
}

impl Signer for RsaSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        if !drawn::ready() {
            return Err(no_random());
        }
        (self.sign)(self.key.clone(), message)
    }

    fn scheme(&self) -> SignatureScheme {
        self.scheme
    }
}

/// 读取私钥。
#[derive(Debug)]
struct Keys;

impl KeyProvider for Keys {
    fn load_private_key(&self, key: PrivateKeyDer<'static>) -> Result<Arc<dyn SigningKey>, Error> {
        let key = RsaKey::read(key.secret_der());
        let key = key.ok_or(Error::General("私钥不是 RSA 的私钥".into()))?;
        Ok(Arc::new(key))
    }
}

/// 各种 RSA 签名方式。每一项依次是：签名方式的名称、验证它的一方的名称、填充方式所在的模块、摘要。
/// 可用的签名方式（[`SCHEMES`]）、各自签名的做法与各自的验证（[`ALGORITHMS`]）均由此得出。
macro_rules! schemes {
    ($(($scheme:ident, $verifier:ident, $padding:ident, $digest:ty)),* $(,)?) => {
        /// 可以验证、可以用来签名的各种签名方式，依签名时优先的次序。
        pub(crate) const SCHEMES: [SignatureScheme; 6] = [$(SignatureScheme::$scheme),*];

        /// 各种签名方式签名的做法，次序同 [`SCHEMES`]。
        const SIGNING: [(SignatureScheme, Sign); 6] = [$((
            SignatureScheme::$scheme,
            |key, message| sign($padding::SigningKey::<$digest>::new(key), message),
        )),*];

        $(
            #[derive(Debug)]
            struct $verifier;

            impl SignatureVerificationAlgorithm for $verifier {
                fn public_key_alg_id(&self) -> AlgorithmIdentifier {
                    alg_id::RSA_ENCRYPTION
                }

                fn signature_alg_id(&self) -> AlgorithmIdentifier {
                    alg_id::$scheme
                }

                fn verify_signature(
                    &self,
                    public_key: &[u8],
                    message: &[u8],
                    signature: &[u8],
                ) -> Result<(), InvalidSignature> {
                    let key = rsa::PublicKey::from_pkcs1_der(public_key).or(Err(InvalidSignature))?;
                    let signature =
                        $padding::Signature::try_from(signature).or(Err(InvalidSignature))?;
                    let key = $padding::VerifyingKey::<$digest>::new(key);
                    key.verify(message, &signature).or(Err(InvalidSignature))
                }
            }
        )*

        /// 各种签名方式的验证。
        pub(crate) static ALGORITHMS: WebPkiSupportedAlgorithms = WebPkiSupportedAlgorithms {
            all: &[$(&$verifier),*],
            mapping: &[$((SignatureScheme::$scheme, &[&$verifier])),*],
        };
    };
}

schemes!(
    (RSA_PKCS1_SHA256, Pkcs1Sha256, pkcs1v15, Sha256),
    (RSA_PKCS1_SHA384, Pkcs1Sha384, pkcs1v15, Sha384),
    (RSA_PKCS1_SHA512, Pkcs1Sha512, pkcs1v15, Sha512),
    (RSA_PSS_SHA256, PssSha256, pss, Sha256),
    (RSA_PSS_SHA384, PssSha384, pss, Sha384),
    (RSA_PSS_SHA512, PssSha512, pss, Sha512),
);

#[cfg(test)]
mod tests {
    extern crate std;

    use std::sync::OnceLock;

    use rustls::crypto::cipher::OutboundChunks;
    use rustls::{ContentType, ProtocolVersion};

    use super::*;
    use crate::secure::forged::Forged;
    use crate::secure::x509;

    fn hex(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .chars()
            .map(|digit| digit.to_digit(16).expect("十六进制") as u8)
            .collect();
        digits
            .chunks(2)
            .map(|pair| pair[0] << 4 | pair[1])
            .collect()
    }

    /// 用例所用的身份：现生成，各条用例共用。
    fn forged() -> &'static Forged {
        static FORGED: OnceLock<Forged> = OnceLock::new();
        FORGED.get_or_init(|| Forged::new([9; 32], 1536, "用例").expect("可以生成"))
    }

    fn key() -> RsaKey {
        RsaKey::read(&forged().key).expect("是 RSA 的私钥")
    }

    #[test]
    fn digests_match_the_published_examples() {
        // 「abc」的摘要。
        let cases: [(&dyn hash::Hash, hash::HashAlgorithm, &str); 2] = [
            (
                &Hash256,
                hash::HashAlgorithm::SHA256,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                &Hash384,
                hash::HashAlgorithm::SHA384,
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
                 8086072ba1e7cc2358baeca134c825a7",
            ),
        ];
        for (hash, algorithm, expected) in cases {
            let expected = hex(expected);
            assert_eq!(hash.hash(b"abc").as_ref(), expected);
            assert_eq!(hash.output_len(), expected.len());
            assert_eq!(hash.algorithm(), algorithm);
            // 分段送入与一次送入相同；中途取得摘要、中途分出一份均不影响其后。
            let mut context = hash.start();
            context.update(b"a");
            let mut fork = context.fork();
            assert_ne!(context.fork_finish().as_ref(), expected);
            context.update(b"bc");
            assert_eq!(context.fork_finish().as_ref(), expected);
            assert_eq!(context.finish().as_ref(), expected);
            fork.update(b"bc");
            assert_eq!(fork.finish().as_ref(), expected);
        }
    }

    #[test]
    fn keyed_digests_match_the_published_examples() {
        // RFC 4231 的第 2 例。
        let cases: [(&dyn crypto::hmac::Hmac, &str); 2] = [
            (
                &Keyed256,
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                &Keyed384,
                "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e\
                 8e2240ca5e69e2c78b3239ecfab21649",
            ),
        ];
        for (keyed, expected) in cases {
            let expected = hex(expected);
            let key = keyed.with_key(b"Jefe");
            let tag = key.sign_concat(b"what do ya ", &[b"want ", b"for "], b"nothing?");
            assert_eq!(tag.as_ref(), expected);
            assert_eq!(keyed.hash_output_len(), expected.len());
            assert_eq!(key.tag_len(), expected.len());
        }
    }

    #[test]
    fn both_sides_of_a_key_exchange_arrive_at_the_same_secret() {
        let groups: [&dyn SupportedKxGroup; 2] = [&X25519, &P256];
        for group in groups {
            let start = |seed: u8| drawn::with([seed; 32], || group.start());
            let ours = start(1).expect("在计算之内");
            let theirs = start(2).expect("在计算之内");
            assert_eq!(ours.group(), group.name());
            let (our_share, their_share) = (ours.pub_key().to_vec(), theirs.pub_key().to_vec());
            assert_ne!(our_share, their_share);
            let first = ours.complete(&their_share).expect("对端的公钥合乎规则");
            let second = theirs.complete(&our_share).expect("对端的公钥合乎规则");
            assert_eq!(first.secret_bytes(), second.secret_bytes());
            assert_eq!(first.secret_bytes().len(), 32);
            // 相同的种子得出相同的临时密钥。
            let again = start(1).expect("在计算之内");
            assert_eq!(again.pub_key(), our_share);
        }
        assert_eq!(X25519.name(), NamedGroup::X25519);
        assert_eq!(P256.name(), NamedGroup::secp256r1);
    }

    #[test]
    fn a_share_that_is_not_a_point_of_the_group_is_refused() {
        // 长度不符；低阶的点；不在曲线上的点。
        let cases: [(&dyn SupportedKxGroup, &[&[u8]]); 2] = [
            (&X25519, &[&[1; 31], &[1; 33], &[0; 32]]),
            (&P256, &[&[4; 10], &[0; 65], &[4; 65]]),
        ];
        for (group, shares) in cases {
            for share in shares {
                let ours = drawn::with([1; 32], || group.start()).expect("在计算之内");
                let refused = ours.complete(share).err();
                assert_eq!(refused, Some(PeerMisbehaved::InvalidKeyShare.into()));
            }
        }
    }

    #[test]
    fn nothing_random_is_available_outside_a_computation() {
        let signer = key().choose_scheme(&SCHEMES).expect("有可用的签名方式");
        drawn::idle(|| {
            let provider = provider(&[]);
            assert!(provider.secure_random.fill(&mut [0; 8]).is_err());
            for group in &provider.kx_groups {
                assert_eq!(group.start().err(), Some(Error::FailedToGetRandomBytes));
            }
            assert_eq!(signer.sign(b"message"), Err(Error::FailedToGetRandomBytes));
        });
        drawn::with([1; 32], || {
            let mut out = [0; 8];
            assert!(provider(&[]).secure_random.fill(&mut out).is_ok());
            assert_ne!(out, [0; 8]);
        });
    }

    #[test]
    fn the_suites_are_those_asked_for_in_that_order() {
        let names = |suites: &[Suite]| {
            let provider = provider(suites);
            let names = provider.cipher_suites.iter().map(|suite| suite.suite());
            names.collect::<Vec<_>>()
        };
        let all = [
            CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256,
            CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
            CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384,
        ];
        assert_eq!(names(&[]), all);
        assert_eq!(names(&Suite::ALL), all);
        assert_eq!(
            names(&[Suite::Aes256Gcm, Suite::ChaCha20Poly1305]),
            [all[2], all[0]]
        );
    }

    #[test]
    fn every_scheme_signs_what_its_counterpart_verifies() {
        let key = key();
        assert_eq!(key.algorithm(), SignatureAlgorithm::RSA);
        let public = x509::subject_public_key(&forged().certificate).expect("有公钥");
        for (index, scheme) in SCHEMES.into_iter().enumerate() {
            // 对端提出的各种方式中只有该种可用时，采用它。
            let offered = [SignatureScheme::ECDSA_NISTP256_SHA256, scheme];
            let signer = key.choose_scheme(&offered).expect("是其中之一");
            assert_eq!(signer.scheme(), scheme);
            let signature = drawn::with([3; 32], || signer.sign(b"message")).expect("可以签名");
            for (other, (mapped, algorithms)) in ALGORITHMS.mapping.iter().enumerate() {
                let verified = algorithms[0].verify_signature(public, b"message", &signature);
                assert_eq!(verified.is_ok(), other == index, "{scheme:?} {mapped:?}");
            }
            let (mapped, algorithms) = ALGORITHMS.mapping[index];
            let verify = |public: &[u8], message: &[u8], signature: &[u8]| {
                algorithms[0].verify_signature(public, message, signature)
            };
            assert_eq!(mapped, scheme);
            // 消息、公钥或签名有出入时不通过。
            assert!(verify(public, b"massage", &signature).is_err());
            assert!(verify(&public[1..], b"message", &signature).is_err());
            assert!(verify(public, b"message", &signature[1..]).is_err());
            assert_eq!(algorithms[0].public_key_alg_id(), alg_id::RSA_ENCRYPTION);
        }
        let identifiers = ALGORITHMS
            .all
            .iter()
            .map(|algorithm| algorithm.signature_alg_id());
        let expected = [
            alg_id::RSA_PKCS1_SHA256,
            alg_id::RSA_PKCS1_SHA384,
            alg_id::RSA_PKCS1_SHA512,
            alg_id::RSA_PSS_SHA256,
            alg_id::RSA_PSS_SHA384,
            alg_id::RSA_PSS_SHA512,
        ];
        assert_eq!(identifiers.collect::<Vec<_>>(), expected);

        // 对端提出几种时，依此处优先的次序取第一种；一种可用的也没有时无从签名。
        let offered = [
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA384,
        ];
        let chosen = key.choose_scheme(&offered).map(|signer| signer.scheme());
        assert_eq!(chosen, Some(SignatureScheme::RSA_PKCS1_SHA384));
        assert!(key
            .choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
            .is_none());
    }

    #[test]
    fn a_private_key_is_read_only_if_it_is_an_rsa_key() {
        let pkcs8 = PrivateKeyDer::Pkcs8(forged().key.clone().into());
        let loaded = Keys.load_private_key(pkcs8).expect("是 RSA 的私钥");
        assert_eq!(loaded.algorithm(), SignatureAlgorithm::RSA);
        let other = PrivateKeyDer::Pkcs8(std::vec![0x30, 0x03, 0x02, 0x01, 0x00].into());
        assert!(Keys.load_private_key(other).is_err());
    }

    fn full_key() -> AeadKey {
        AeadKey::from([7; 32])
    }

    fn handshake(payload: &[u8]) -> OutboundPlainMessage<'_> {
        OutboundPlainMessage {
            typ: ContentType::Handshake,
            version: ProtocolVersion::TLSv1_2,
            payload: OutboundChunks::Single(payload),
        }
    }

    /// 以 `decrypter` 解开一条握手消息：`sealed` 是连同 5 字节的头在内的整条记录。
    fn open(
        decrypter: &mut dyn MessageDecrypter,
        sealed: &[u8],
        sequence: u64,
    ) -> Result<Vec<u8>, Error> {
        let mut sealed = sealed.to_vec();
        let kind = ContentType::Handshake;
        let message = InboundOpaqueMessage::new(kind, ProtocolVersion::TLSv1_2, &mut sealed[5..]);
        let plain = decrypter.decrypt(message, sequence)?;
        Ok(plain.payload.to_vec())
    }

    #[test]
    fn handshake_messages_are_sealed_and_opened_with_the_agreed_keys() {
        // 密钥为 32 字节的两种：AES-128 的密钥无从在此构造，由握手的用例覆盖。
        let algorithms: [(&dyn Tls12AeadAlgorithm, usize); 2] =
            [(AES_256_GCM.aead_alg, 8), (CHACHA20_POLY1305.aead_alg, 0)];
        for (algorithm, explicit) in algorithms {
            let shape = algorithm.key_block_shape();
            assert_eq!(
                (shape.enc_key_len, shape.explicit_nonce_len),
                (32, explicit)
            );
            let iv = std::vec![9; shape.fixed_iv_len];
            let extra = std::vec![5; explicit];
            let mut encrypter = algorithm.encrypter(full_key(), &iv, &extra);
            let mut decrypter = algorithm.decrypter(full_key(), &iv);
            let plain = b"finished";
            let sealed = encrypter
                .encrypt(handshake(plain), 3)
                .expect("可以加密")
                .encode();
            assert_eq!(
                sealed.len(),
                5 + encrypter.encrypted_payload_len(plain.len())
            );
            assert_eq!(sealed.len(), 5 + explicit + plain.len() + TAG);
            assert_eq!(open(&mut *decrypter, &sealed, 3), Ok(plain.to_vec()));

            // 序号不符、内容被改动、短得不成一条消息：拒绝。
            assert_eq!(open(&mut *decrypter, &sealed, 4), Err(Error::DecryptError));
            let mut changed = sealed.clone();
            changed[sealed.len() - 1] ^= 1;
            assert_eq!(open(&mut *decrypter, &changed, 3), Err(Error::DecryptError));
            let short = &sealed[..5 + explicit + TAG - 1];
            assert_eq!(open(&mut *decrypter, short, 3), Err(Error::DecryptError));
            // 另一把密钥无法解开。
            let mut other = algorithm.decrypter(AeadKey::from([8; 32]), &iv);
            assert_eq!(open(&mut *other, &sealed, 3), Err(Error::DecryptError));

            // 握手完成之后取出的密钥即此处所用的密钥，随机数的底数是固定的部分与写明的部分相接。
            let secrets = algorithm
                .extract_keys(full_key(), &iv, &extra)
                .expect("长度相符");
            let (key, base) = match &secrets {
                ConnectionTrafficSecrets::Aes256Gcm { key, iv } => (key, iv),
                ConnectionTrafficSecrets::Chacha20Poly1305 { key, iv } => (key, iv),
                _ => panic!("不是所用的加密方式"),
            };
            assert_eq!(key.as_ref(), [7; 32]);
            assert_eq!(base.as_ref(), [&iv[..], &extra[..]].concat());
            assert!(algorithm
                .extract_keys(full_key(), &iv[1..], &extra)
                .is_err());
        }
        let shape = AES_128_GCM.aead_alg.key_block_shape();
        assert_eq!(
            (
                shape.enc_key_len,
                shape.fixed_iv_len,
                shape.explicit_nonce_len
            ),
            (16, 4, 8)
        );
        let secrets = AES_128_GCM
            .aead_alg
            .extract_keys(full_key(), &[9; 4], &[5; 8]);
        assert!(matches!(
            secrets,
            Ok(ConnectionTrafficSecrets::Aes128Gcm { .. })
        ));
        assert!(AES_128_GCM
            .aead_alg
            .extract_keys(full_key(), &[9; 4], &[5; 7])
            .is_err());
    }

    #[test]
    fn keys_of_the_wrong_length_seal_and_open_nothing() {
        // AES-128 的密钥是 16 字节；其余两例中随机数的底数长度不符。
        let cases: [(&dyn Tls12AeadAlgorithm, &[u8], &[u8]); 3] = [
            (AES_128_GCM.aead_alg, &[9; 4], &[5; 8]),
            (AES_256_GCM.aead_alg, &[9; 3], &[5; 8]),
            (CHACHA20_POLY1305.aead_alg, &[9; 11], &[]),
        ];
        for (algorithm, iv, extra) in cases {
            let mut encrypter = algorithm.encrypter(full_key(), iv, extra);
            assert_eq!(encrypter.encrypted_payload_len(5), 5);
            let sealed = encrypter.encrypt(handshake(b"finished"), 0);
            assert_eq!(sealed.err(), Some(Error::EncryptError));
            let mut decrypter = algorithm.decrypter(full_key(), iv);
            assert_eq!(open(&mut *decrypter, &[0; 60], 0), Err(Error::DecryptError));
        }
        // 随机数中写明的部分长度不符时同样无从加密。
        let mut encrypter = AES_256_GCM.aead_alg.encrypter(full_key(), &[9; 4], &[5; 7]);
        assert!(encrypter.encrypt(handshake(b"finished"), 0).is_err());
    }
}
