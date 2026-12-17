//! SRP-6a：配对的前四步。手机用口令向配件证明身份，口令本身不在线上传输；双方各自计算出同一把会话密钥。
//!
//! 群采用 RFC 5054 的 3072 位群，生成元 g = 5，散列 H 为 SHA-512，用户名固定为 `Pair-Setup`。各个量：
//!
//! - x = H(盐 | H(用户名 ":" 口令))，验证值 v = g^x
//! - 配件的公钥 B = k·v + g^b，其中 k = H(N | PAD(g))
//! - 手机的公钥 A = g^a
//! - u = H(PAD(A) | PAD(B))
//! - 共享值 S：配件计算 (A·v^u)^b，手机计算 (B − k·v)^(a + u·x)
//! - 会话密钥 K = H(S)
//! - 手机的证明 M1 = H(H(N) xor H(g) | H(用户名) | 盐 | A | PAD(B) | K)
//! - 配件的证明 M2 = H(PAD(A) | M1 | K)
//!
//! PAD 表示在前面补零到 384 字节，未写 PAD 之处不带前导零。两种写法只在该数恰好以零字节开头时结果不同，
//! 概率各约为 1/256，因此每一处采用哪种写法都由以零字节开头的对照值核对。
//!
//! 每一侧各有若干次模幂，是配对中最耗时的计算。此处的函数均不做 I/O，结果只取决于参数。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayCrypto/SRP6aClient.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

use crypto_bigint::modular::{ConstMontyForm, ConstMontyParams};
use crypto_bigint::{CtEq, Encoding, U256, U3072, U512};
use sha2::{Digest, Sha512};
use zeroize::Zeroize;

/// 盐的字节数。
pub const SALT: usize = 16;
/// 每一侧各自选取的随机数（a、b）的字节数。
pub const SECRET: usize = 32;
/// 公钥按定长表示时的字节数。
pub const PUBLIC: usize = 384;
/// 证明的字节数。
pub const PROOF: usize = 64;
/// 会话密钥的字节数。
pub const KEY: usize = 64;

const USER: &[u8] = b"Pair-Setup";
const GENERATOR: u8 = 5;

mod group {
    use crypto_bigint::{const_monty_params, U3072};

    const_monty_params!(
        Modulus,
        U3072,
        "ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74\
         020bbea63b139b22514a08798e3404ddef9519b3cd3a431b302b0a6df25f1437\
         4fe1356d6d51c245e485b576625e7ec6f44c42e9a637ed6b0bff5cb6f406b7ed\
         ee386bfb5a899fa5ae9f24117c4b1fe649286651ece45b3dc2007cb8a163bf05\
         98da48361c55d39a69163fa8fd24cf5f83655d23dca3ad961c62f356208552bb\
         9ed529077096966d670c354e4abc9804f1746c08ca18217c32905e462e36ce3b\
         e39e772c180e86039b2783a2ec07a28fb5c55df06f4c52c9de2bcbf695581718\
         3995497cea956ae515d2261898fa051015728e5a8aaac42dad33170d04507a33\
         a85521abdf1cba64ecfb850458dbef0a8aea71575d060c7db3970f85a6e1e4c7\
         abf5ae8cdb0933d71e8c94e04a25619dcee3d2261ad2ee6bf12ffa06d98a0864\
         d87602733ec86a64521f2b18177b200cbbe117577a615d6c770988c0bad946e2\
         08e24fa074e5ab3143db5bfce0fd108e4b82d120a93ad2caffffffffffffffff",
        "RFC 5054 的 3072 位群的模数 N。"
    );
}

use group::Modulus;

/// 模 N 的一个数。
type Element = ConstMontyForm<Modulus, { U3072::LIMBS }>;

/// 双方协商完成之后各自持有的内容。
pub struct Session {
    /// 会话密钥 K。
    pub key: [u8; KEY],
    /// 手机的证明 M1。
    pub phone_proof: [u8; PROOF],
    /// 配件的证明 M2。
    pub accessory_proof: [u8; PROOF],
}

impl Drop for Session {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// 手机的公钥不在 1 与 N − 1 之间，或其证明不符：手机不知道口令。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

/// 配件一侧：发送给手机的盐与公钥，以及等待手机答复期间需要保存的内容。
pub struct Challenge {
    salt: [u8; SALT],
    secret: U256,
    verifier: Element,
    public: U3072,
}

impl Challenge {
    /// 由口令、盐、配件自身的随机数计算出验证值与公钥。盐与随机数每次配对都须新取。
    pub fn new(pin: &str, salt: [u8; SALT], secret: [u8; SECRET]) -> Self {
        let secret = U256::from_be_bytes(secret.into());
        let verifier = generator().pow(&exponent(pin, &salt));
        let public = (multiplier() * verifier + generator().pow(&secret)).retrieve();
        Challenge {
            salt,
            secret,
            verifier,
            public,
        }
    }

    pub fn salt(&self) -> [u8; SALT] {
        self.salt
    }

    /// 配件的公钥 B，线上的表示：定长。
    pub fn public(&self) -> [u8; PUBLIC] {
        padded(&self.public)
    }

    /// 核对手机答复的公钥与证明。相符时给出会话密钥与应答给手机的证明。
    pub fn answer(&self, public: &[u8], proof: &[u8]) -> Result<Session, Refused> {
        let phone = element(public).ok_or(Refused)?;
        let scrambler = scrambler(&phone, &self.public);
        let shared = (Element::new(&phone) * self.verifier.pow(&scrambler)).pow(&self.secret);
        let session = conclude(&self.salt, &phone, &self.public, &shared);
        if proof.ct_eq(&session.phone_proof).to_bool() {
            Ok(session)
        } else {
            Err(Refused)
        }
    }
}

impl Drop for Challenge {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.verifier.zeroize();
    }
}

/// 手机一侧答复配件的内容。
pub struct Response {
    /// 手机的公钥 A，线上的表示：不带前导零。
    pub public: Vec<u8>,
    pub session: Session,
}

/// 手机一侧：收到盐与配件的公钥之后，由口令与自身的随机数计算出答复。配件的公钥不在 1 与 N − 1 之间时为 `None`。
pub fn respond(pin: &str, salt: &[u8], public: &[u8], secret: [u8; SECRET]) -> Option<Response> {
    let accessory = element(public)?;
    let secret = U256::from_be_bytes(secret.into());
    let exponent = exponent(pin, salt);
    let phone = generator().pow(&secret).retrieve();
    let scrambler = scrambler(&phone, &accessory);
    let base = Element::new(&accessory) - multiplier() * generator().pow(&exponent);
    let shared = base.pow(&secret) * base.pow(&scrambler).pow(&exponent);
    Some(Response {
        public: stripped(&padded(&phone)).to_vec(),
        session: conclude(salt, &phone, &accessory, &shared),
    })
}

/// 由两把公钥与共享值计算出会话密钥与双方的证明。
fn conclude(salt: &[u8], phone: &U3072, accessory: &U3072, shared: &Element) -> Session {
    let key = hash(&[stripped(&padded(&shared.retrieve()))]);
    let mut group = hash(&[&padded(Modulus::PARAMS.modulus().as_ref())]);
    for (mixed, byte) in group.iter_mut().zip(hash(&[&[GENERATOR]])) {
        *mixed ^= byte;
    }
    let phone_proof = hash(&[
        &group,
        &hash(&[USER]),
        salt,
        stripped(&padded(phone)),
        &padded(accessory),
        &key,
    ]);
    let accessory_proof = hash(&[&padded(phone), &phone_proof, &key]);
    Session {
        key,
        phone_proof,
        accessory_proof,
    }
}

fn generator() -> Element {
    Element::new(&U3072::from_u8(GENERATOR))
}

/// k = H(N | PAD(g))。
fn multiplier() -> Element {
    let modulus = padded(Modulus::PARAMS.modulus().as_ref());
    let generator = padded(&U3072::from_u8(GENERATOR));
    Element::new(&U512::from_be_bytes(hash(&[&modulus, &generator]).into()).resize())
}

/// x = H(盐 | H(用户名 ":" 口令))。
fn exponent(pin: &str, salt: &[u8]) -> U512 {
    let inner = hash(&[USER, b":", pin.as_bytes()]);
    U512::from_be_bytes(hash(&[salt, &inner]).into())
}

/// u = H(PAD(A) | PAD(B))。
fn scrambler(phone: &U3072, accessory: &U3072) -> U512 {
    U512::from_be_bytes(hash(&[&padded(phone), &padded(accessory)]).into())
}

/// 线上收到的一把公钥：至多 384 字节，值在 1 与 N − 1 之间。
///
/// 公钥是 N 的倍数时共享值恒为零，不知道口令的一方也能计算出证明。
fn element(wire: &[u8]) -> Option<U3072> {
    let mut bytes = [0; PUBLIC];
    let lead = PUBLIC.checked_sub(wire.len())?;
    bytes.get_mut(lead..)?.copy_from_slice(wire);
    let value = U3072::from_be_bytes(bytes.into());
    (value != U3072::ZERO && value < *Modulus::PARAMS.modulus().as_ref()).then_some(value)
}

fn padded(value: &U3072) -> [u8; PUBLIC] {
    value.to_be_bytes().into()
}

fn stripped(bytes: &[u8]) -> &[u8] {
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    bytes.get(zeros..).unwrap_or_default()
}

fn hash(parts: &[&[u8]]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}
