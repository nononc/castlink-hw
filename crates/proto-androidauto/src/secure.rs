//! 握手与加密：连接建立之后，车机与手机先进行一次 TLS 1.2 的握手，此后各帧的正文均加密。
//!
//! 握手的字节不直接出现在连接上：它们装在控制通道的消息中往来（见 [`crate::message::control::HANDSHAKE`]）。
//! 车机一侧是握手的发起方，并出示它的证书；手机一侧是应答方，同样出示证书。握手完成之后不再有握手的字节，
//! 每一帧的正文各是一条记录（见 [`record`]）。
//!
//! 握手由 rustls 进行，所用的算法见 `provider`。握手的每一步含有公钥运算，交给运行环境执行（[`Work`]）：
//! 状态机把收到的握手字节连同握手的状态交出，得到待发出的握手字节与结果（[`Worked`]）——仍在进行、已经完成
//! 或已经失败。完成时得到两个方向的密钥（[`Keys`]），记录的加密与解密由状态机自行进行。
//! 每一步所用的随机字节由该步带有的种子生成（见 `drawn`）：输入相同则结果相同。
//!
//! 对端的证书不核对签发链、有效期与名称，只核对握手中的签名确由该证书中的公钥作出：两侧出示的证书
//! 由各自的厂商签发，此处没有可据以核对的根证书。双方的证书须是 RSA 的证书。

mod drawn;
pub mod forged;
mod provider;
pub mod record;
pub mod x509;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;

use box_types::Job;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ResolvesClientCert, Resumption, UnbufferedClientConnection};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{
    ClientHello, NoServerSessionStorage, ResolvesServerCert, UnbufferedServerConnection,
};
use rustls::sign::CertifiedKey;
use rustls::time_provider::TimeProvider;
use rustls::unbuffered::{
    ConnectionState, EncodeError, EncodeTlsData, InsufficientSizeError, UnbufferedStatus,
};
use rustls::version::TLS12;
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme,
};

pub use self::provider::Suite;
pub use self::record::Keys;

/// 握手中发起的一方称呼对端所用的名称。不随握手发出。
const NAME: &str = "android.auto";
/// 为一段待发出的握手字节预留的长度。不足时按 rustls 给出的长度重新预留。
const ROOM: usize = 4096;

/// 出示给对端的证书，以及与之相配的私钥。
#[derive(Clone, Debug)]
pub struct Identity(Arc<CertifiedKey>);

/// 证书或私钥无法使用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unusable {
    /// 没有证书。
    NoCertificate,
    /// 证书中没有可用的公钥。
    Certificate,
    /// 私钥不是 PKCS#8 或 PKCS#1 写法的 RSA 私钥。
    Key,
    /// 文本不是 PEM 的写法，或其中没有所需的内容。
    Text,
}

impl Identity {
    /// 由 DER 编码的证书与私钥构造。`chain` 中出示者自身的证书在前，其后是签发它的各张证书。
    pub fn new(chain: Vec<Vec<u8>>, key: &[u8]) -> Result<Identity, Unusable> {
        let own = chain.first().ok_or(Unusable::NoCertificate)?;
        x509::subject_public_key(own).ok_or(Unusable::Certificate)?;
        let key = provider::RsaKey::read(key).ok_or(Unusable::Key)?;
        let chain = chain.into_iter().map(CertificateDer::from).collect();
        Ok(Identity(Arc::new(CertifiedKey::new(chain, Arc::new(key)))))
    }

    /// 由 PEM 写法的证书与私钥构造。
    pub fn from_pem(chain: &[u8], key: &[u8]) -> Result<Identity, Unusable> {
        let chain = CertificateDer::pem_slice_iter(chain)
            .map(|certificate| certificate.map(|certificate| certificate.to_vec()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Unusable::Text)?;
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| Unusable::Text)?;
        Identity::new(chain, key.secret_der())
    }

    /// 出示者自身的证书，DER 编码。
    pub fn certificate(&self) -> &[u8] {
        self.0.cert.first().map_or(&[], |certificate| certificate)
    }
}

impl ResolvesClientCert for Identity {
    fn resolve(&self, _hints: &[&[u8]], _schemes: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

impl ResolvesServerCert for Identity {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// 握手中的签名是否确由 `certificate` 中的公钥作出。
fn signed(
    message: &[u8],
    certificate: &CertificateDer<'_>,
    signature: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, Error> {
    let key = x509::subject_public_key(certificate)
        .ok_or(Error::General("对端的证书中没有可用的公钥".into()))?;
    let algorithms = provider::ALGORITHMS
        .mapping
        .iter()
        .filter(|(scheme, _)| *scheme == signature.scheme)
        .flat_map(|(_, algorithms)| algorithms.iter());
    for algorithm in algorithms {
        if algorithm
            .verify_signature(key, message, signature.signature())
            .is_ok()
        {
            return Ok(HandshakeSignatureValid::assertion());
        }
    }
    Err(Error::General("握手中的签名与对端的证书不符".into()))
}

/// 对端的证书：不核对签发链，只核对握手中的签名。
#[derive(Debug)]
struct Unchained;

/// 握手中的签名的验证：发起的一方与应答的一方所用的接口各有一份，内容相同。
macro_rules! signatures {
    () => {
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            certificate: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            signed(message, certificate, signature)
        }

        fn verify_tls13_signature(
            &self,
            message: &[u8],
            certificate: &CertificateDer<'_>,
            signature: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            signed(message, certificate, signature)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            provider::SCHEMES.to_vec()
        }
    };
}

impl ServerCertVerifier for Unchained {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }

    signatures!();
}

impl ClientCertVerifier for Unchained {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Ok(ClientCertVerified::assertion())
    }

    signatures!();
}

/// 握手不使用当前的时刻：证书的有效期不予核对。给出固定的时刻。
#[derive(Debug)]
struct Still;

impl TimeProvider for Still {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(Duration::ZERO))
    }
}

/// 一次握手中的一方。
enum Side {
    Client(UnbufferedClientConnection),
    Server(UnbufferedServerConnection),
}

/// 进行中的一次握手。
pub struct Session {
    side: Side,
    /// 已收到、尚未被握手取用的字节。
    pending: Vec<u8>,
}

fn client(identity: Identity, suites: &[Suite]) -> Result<Side, Error> {
    let provider = Arc::new(provider::provider(suites));
    let mut config = ClientConfig::builder_with_details(provider, Arc::new(Still))
        .with_protocol_versions(&[&TLS12])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Unchained))
        .with_client_cert_resolver(Arc::new(identity));
    config.resumption = Resumption::disabled();
    config.enable_sni = false;
    config.enable_secret_extraction = true;
    let name = ServerName::try_from(NAME).map_err(|_| Error::General("名称不合规则".into()))?;
    UnbufferedClientConnection::new(Arc::new(config), name).map(Side::Client)
}

fn server(identity: Identity, suites: &[Suite]) -> Result<Side, Error> {
    let provider = Arc::new(provider::provider(suites));
    let mut config = ServerConfig::builder_with_details(provider, Arc::new(Still))
        .with_protocol_versions(&[&TLS12])?
        .with_client_cert_verifier(Arc::new(Unchained))
        .with_cert_resolver(Arc::new(identity));
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.enable_secret_extraction = true;
    UnbufferedServerConnection::new(Arc::new(config)).map(Side::Server)
}

/// 握手的一步：交给运行环境执行的计算。
pub struct Work {
    /// 该步所用的随机字节的种子。
    seed: [u8; 32],
    step: Step,
}

enum Step {
    /// 发起握手。
    Begin(Identity, Vec<Suite>),
    /// 应答握手：其中的字节是发起的一方送来的第一段。
    Accept(Identity, Vec<Suite>, Vec<u8>),
    /// 对端又送来一段字节。
    Advance(Box<Session>, Vec<u8>),
}

impl Work {
    /// 发起握手并出示 `identity`：得到第一段待发出的字节。提出的加密方式是 `suites`，依优先的次序；
    /// 为空时取 [`Suite::ALL`]。
    pub fn begin(seed: [u8; 32], identity: Identity, suites: &[Suite]) -> Work {
        Work {
            seed,
            step: Step::Begin(identity, suites.to_vec()),
        }
    }

    /// 应答握手并出示 `identity`。`incoming` 是对端送来的第一段字节。接受的加密方式是 `suites`，
    /// 为空时取 [`Suite::ALL`]；在对端提出的各种之中，取对端最优先的一种。
    pub fn accept(seed: [u8; 32], identity: Identity, suites: &[Suite], incoming: Vec<u8>) -> Work {
        Work {
            seed,
            step: Step::Accept(identity, suites.to_vec(), incoming),
        }
    }

    /// 继续握手。`incoming` 是对端又送来的一段字节。
    pub fn advance(seed: [u8; 32], session: Box<Session>, incoming: Vec<u8>) -> Work {
        Work {
            seed,
            step: Step::Advance(session, incoming),
        }
    }
}

impl fmt::Debug for Work {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.step {
            Step::Begin(..) => "Work(Begin)",
            Step::Accept(..) => "Work(Accept)",
            Step::Advance(..) => "Work(Advance)",
        })
    }
}

/// 握手的一步的结果。
pub struct Worked {
    /// 待发给对端的握手字节。可以为空。
    pub outgoing: Vec<u8>,
    pub outcome: Outcome,
}

/// 握手进行到何处。
pub enum Outcome {
    /// 仍在进行：等待对端的下一段字节。
    Pending(Box<Session>),
    /// 已经完成：两个方向的密钥。`outgoing` 中的字节仍须不加密地发给对端。
    Established(Box<Keys>),
    /// 已经失败，并说明原因。`outgoing` 中可以有一条告警，使对端得知。
    Failed(String),
}

impl fmt::Debug for Worked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let outcome = match &self.outcome {
            Outcome::Pending(_) => "Pending",
            Outcome::Established(_) => "Established",
            Outcome::Failed(_) => "Failed",
        };
        write!(formatter, "Worked({} 字节，{outcome})", self.outgoing.len())
    }
}

impl Job for Work {
    type Done = Worked;

    fn run(self) -> Worked {
        drawn::with(self.seed, || {
            let (side, incoming) = match self.step {
                Step::Begin(identity, suites) => (client(identity, &suites), Vec::new()),
                Step::Accept(identity, suites, incoming) => (server(identity, &suites), incoming),
                Step::Advance(session, incoming) => {
                    let Session { side, mut pending } = *session;
                    pending.extend_from_slice(&incoming);
                    (Ok(side), pending)
                }
            };
            match side {
                Ok(side) => Session {
                    side,
                    pending: incoming,
                }
                .pump(),
                Err(error) => Worked {
                    outgoing: Vec::new(),
                    outcome: Outcome::Failed(format!("{error:?}")),
                },
            }
        })
    }
}

/// 握手推进一次之后须做的事。
enum Next {
    /// 再推进一次。
    Again,
    /// 等待对端的字节。
    Starved,
    /// 握手已经完成。
    Ready,
    Failed(String),
}

/// 把待发出的握手字节追加到 `outgoing`。
fn encode<Data>(state: &mut EncodeTlsData<'_, Data>, outgoing: &mut Vec<u8>) -> Next {
    let start = outgoing.len();
    let mut room = ROOM;
    loop {
        outgoing.resize(start + room, 0);
        match state.encode(outgoing.get_mut(start..).unwrap_or_default()) {
            Ok(written) => {
                outgoing.truncate(start + written);
                return Next::Again;
            }
            Err(EncodeError::InsufficientSize(InsufficientSizeError { required_size })) => {
                room = required_size;
            }
            Err(EncodeError::AlreadyEncoded) => {
                outgoing.truncate(start);
                return Next::Failed(String::from("握手的字节被重复取出"));
            }
        }
    }
}

/// 处理握手推进一次所得的状态：返回已取用的字节数与其后须做的事。
fn settle<Data>(status: UnbufferedStatus<'_, '_, Data>, outgoing: &mut Vec<u8>) -> (usize, Next) {
    let UnbufferedStatus { discard, state } = status;
    let next = match state {
        Err(error) => Next::Failed(format!("{error:?}")),
        Ok(ConnectionState::EncodeTlsData(mut state)) => encode(&mut state, outgoing),
        Ok(ConnectionState::TransmitTlsData(state)) => {
            state.done();
            Next::Again
        }
        Ok(ConnectionState::BlockedHandshake) => Next::Starved,
        Ok(ConnectionState::WriteTraffic(_)) => Next::Ready,
        Ok(_) => Next::Failed(String::from("握手期间收到握手之外的内容，或对端已关闭")),
    };
    (discard, next)
}

impl Session {
    /// 以已收到的字节推进握手，直至须等待对端、完成或失败。
    fn pump(mut self) -> Worked {
        let mut outgoing = Vec::new();
        loop {
            let outcome = match self.advance(&mut outgoing) {
                Next::Again => continue,
                Next::Starved => Outcome::Pending(Box::new(self)),
                Next::Ready => self.finish(),
                Next::Failed(reason) => {
                    self.alert(&mut outgoing);
                    Outcome::Failed(reason)
                }
            };
            return Worked { outgoing, outcome };
        }
    }

    /// 握手失败之后，其中可以留有一条待发给对端的告警：把它追加到 `outgoing`，对端由此得知失败的原因。
    ///
    /// 只再推进一次：告警先于余下的输入被取出，取出之后不得再推进，否则余下的输入被当作握手继续处理。
    fn alert(&mut self, outgoing: &mut Vec<u8>) {
        self.advance(outgoing);
    }

    /// 推进握手一次。已被握手取用的字节随即移除：握手要求每次交给它的是此前余下的字节。
    fn advance(&mut self, outgoing: &mut Vec<u8>) -> Next {
        let (discard, next) = match &mut self.side {
            Side::Client(connection) => {
                settle(connection.process_tls_records(&mut self.pending), outgoing)
            }
            Side::Server(connection) => {
                settle(connection.process_tls_records(&mut self.pending), outgoing)
            }
        };
        let discard = discard.min(self.pending.len());
        self.pending.drain(..discard);
        next
    }

    /// 握手已经完成：取出两个方向的密钥。
    fn finish(self) -> Outcome {
        if !self.pending.is_empty() {
            return Outcome::Failed(String::from("握手完成之后仍有握手的字节"));
        }
        // 握手完成之后没有密钥的更新，也不使用会话票据：连接余下的状态不再需要。
        let secrets = match self.side {
            Side::Client(connection) => connection
                .dangerous_into_kernel_connection()
                .map(|(secrets, _)| secrets),
            Side::Server(connection) => connection
                .dangerous_into_kernel_connection()
                .map(|(secrets, _)| secrets),
        };
        match secrets.map(Keys::new) {
            Ok(Some(keys)) => Outcome::Established(Box::new(keys)),
            Ok(None) => Outcome::Failed(String::from("商定的加密方式不受支持")),
            Err(error) => Outcome::Failed(format!("{error:?}")),
        }
    }
}
