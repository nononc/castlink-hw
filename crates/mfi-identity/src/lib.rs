//! 配件身份：以一把 P-256 私钥与一份证书链回答认证所需的证书与签名。
//!
//! [`Signer`] 提供配件身份的边界（`box_types::identity::Identity`）：请求证书时交出构造时给出的证书链，
//! 请求签名时以私钥对挑战做 ECDSA（P-256）签名。签名是确定性的（RFC 6979），不需要随机数；
//! 输出为裸的 `r‖s`（RFC 4754，各 32 字节，共 64 字节），挑战即待签名的摘要，不再另行散列。
//!
//! 私钥与证书不在本机生成：由运行环境自认证芯片或文件给出。真机上尚未验证。
//!
//! [`Signer::from_directory`] 自一个目录中的两份文件构造：证书链 `certificate.p7b` 与私钥 `private.x963`。
//! 证书与私钥放在仓库之外的本地目录，不入库。

use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::path::Path;

use bytes::Bytes;
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};

use box_ports::Port;
use box_types::identity::{Identity, Notice, Request};
use box_types::{
    Boundary, Input, InputOf, Instant, Job, Machine, Nothing, Output, OutputOf, Supply,
};

/// 证书链的文件名。
const CERTIFICATE: &str = "certificate.p7b";
/// 私钥的文件名。
const PRIVATE_KEY: &str = "private.x963";
/// 身份文件至多的字节数：超过即不像身份文件，不予读取。
const MOST_BYTES: u64 = 64 * 1024;

/// X9.63 私钥的长度：未压缩的公钥点（`0x04` 与各 32 字节的 X、Y）其后是 32 字节的私钥标量。
const X963_LEN: usize = 1 + 32 + 32 + 32;
/// 挑战的长度：P-256 的摘要为 32 字节。
const CHALLENGE_LEN: usize = 32;

/// 证书或私钥不合要求。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invalid {
    /// 私钥不是 97 字节的 X9.63 表示。
    KeyLength,
    /// 由私钥标量无法得出一把 P-256 私钥。
    Key,
    /// X9.63 中的公钥点与私钥标量不是一套。
    Mismatch,
}

impl fmt::Display for Invalid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self {
            Invalid::KeyLength => "私钥不是 97 字节的 P-256 X9.63 表示",
            Invalid::Key => "私钥标量无法得出一把 P-256 私钥",
            Invalid::Mismatch => "证书与私钥不是一套：X9.63 中的公钥点与私钥标量不符",
        };
        formatter.write_str(reason)
    }
}

/// 自目录读取配件身份时的错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Load {
    /// 某份文件不存在或无法读取。
    Unreadable(&'static str),
    /// 某份文件过大，不像身份文件。
    TooLarge(&'static str),
    /// 证书或私钥不合要求。
    Invalid(Invalid),
}

impl fmt::Display for Load {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Load::Unreadable(file) => write!(formatter, "{file} 不存在或无法读取"),
            Load::TooLarge(file) => write!(formatter, "{file} 过大，不像身份文件"),
            Load::Invalid(invalid) => write!(formatter, "{invalid}"),
        }
    }
}

impl std::error::Error for Load {}

/// 配件身份：以一把 P-256 私钥与一份证书链回答证书与签名的请求。
///
/// 每项请求都交给运行环境计算（emit 一项计算），结果经 [`Input::Done`] 送回后才上报，与认证芯片、
/// 远程签名服务的答复可能很慢相符。请求证书给出证书链；请求签名以私钥对挑战做 ECDSA（P-256）签名。
pub struct Signer {
    certificate: Bytes,
    key: SigningKey,
    outputs: VecDeque<OutputOf<Signer>>,
}

impl Signer {
    /// 以证书链 `certificate` 与 X9.63 表示的私钥 `x963` 构造。
    ///
    /// `x963` 是 97 字节：未压缩的公钥点（65 字节）其后是 32 字节的私钥标量。其中的公钥点须与私钥标量相符，
    /// 否则证书与私钥不是一套，握手时车机一侧验签必然失败，此处即拒绝。
    pub fn from_x963(certificate: impl Into<Bytes>, x963: &[u8]) -> Result<Self, Invalid> {
        if x963.len() != X963_LEN {
            return Err(Invalid::KeyLength);
        }
        let (point, scalar) = x963.split_at(1 + 32 + 32);
        let key = SigningKey::from_slice(scalar).map_err(|_| Invalid::Key)?;
        let derived = VerifyingKey::from(&key).to_sec1_point(false);
        if derived.as_bytes() != point {
            return Err(Invalid::Mismatch);
        }
        Ok(Signer {
            certificate: certificate.into(),
            key,
            outputs: VecDeque::new(),
        })
    }

    /// 自 `directory` 中的两份文件构造：证书链 `certificate.p7b` 与 X9.63 表示的私钥 `private.x963`。
    ///
    /// 两份文件须存在、可读且不过大（各不超过 64 KiB）；证书与私钥须是一套（见 [`Signer::from_x963`]）。
    pub fn from_directory(directory: impl AsRef<Path>) -> Result<Self, Load> {
        let directory = directory.as_ref();
        let certificate = read(directory, CERTIFICATE)?;
        let key = read(directory, PRIVATE_KEY)?;
        Signer::from_x963(certificate, &key).map_err(Load::Invalid)
    }

    /// 对挑战做签名；挑战不是 [`CHALLENGE_LEN`] 字节时没有。
    fn sign(&self, challenge: &[u8]) -> Option<Bytes> {
        if challenge.len() != CHALLENGE_LEN {
            return None;
        }
        let signature: Signature = self.key.sign_prehash(challenge).ok()?;
        Some(Bytes::copy_from_slice(&signature.to_bytes()))
    }

    /// 一项请求的答复。
    fn answer(&self, request: Request) -> Notice {
        match request {
            Request::Certificate => Notice::Certificate(self.certificate.clone()),
            Request::Sign { challenge } => match self.sign(&challenge) {
                Some(signature) => Notice::Signature(signature),
                None => Notice::Unavailable,
            },
        }
    }
}

/// 提供配件身份边界的端口，供经端口驱动的状态机使用：每项要求当即算出答复，按要求提出的先后给出。
pub struct Attestor {
    signer: Signer,
    notices: VecDeque<Notice>,
}

impl Attestor {
    /// 以 `signer` 持有的证书与私钥答复。
    pub fn new(signer: Signer) -> Self {
        Attestor {
            signer,
            notices: VecDeque::new(),
        }
    }
}

impl Port<Identity> for Attestor {
    fn request(&mut self, request: Request) {
        self.notices.push_back(self.signer.answer(request));
    }

    fn poll(&mut self) -> Option<Notice> {
        self.notices.pop_front()
    }

    fn pull(&mut self, _supply: &mut dyn Supply<<Identity as Boundary>::Lane>) -> bool {
        false
    }
}

/// 读取 `directory` 中名为 `name` 的身份文件：不存在、无法读取或过大时给出错误。
fn read(directory: &Path, name: &'static str) -> Result<Vec<u8>, Load> {
    let path = directory.join(name);
    let size = fs::metadata(&path)
        .map_err(|_| Load::Unreadable(name))?
        .len();
    if size > MOST_BYTES {
        return Err(Load::TooLarge(name));
    }
    fs::read(&path).map_err(|_| Load::Unreadable(name))
}

/// 一项请求的答复，由运行环境送回。
pub struct Answer(Notice);

impl Job for Answer {
    type Done = Notice;

    fn run(self) -> Notice {
        self.0
    }
}

impl Machine for Signer {
    type Down = Nothing;
    type Up = Identity;
    type Job = Answer;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Above(request) => Output::Job(Answer(self.answer(request))),
            Input::Done(notice) => Output::Above(notice),
            Input::Tick => return,
            Input::Below(never) => match never {},
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use box_types::Strict;
    use p256::ecdsa::signature::hazmat::PrehashVerifier;

    use super::*;

    /// 一把固定的测试私钥标量：非零、小于曲线的阶，构成一把有效的 P-256 私钥。
    const SCALAR: [u8; 32] = [
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF,
        0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0xFE, 0xDC, 0xBA, 0x98, 0x76, 0x54, 0x32,
        0x10, 0x0F,
    ];
    /// 一份证书链的占位内容：原样出示，不解析。
    const CERTIFICATE_BYTES: &[u8] = b"a fake certificate chain";

    /// 测试私钥对应的验证密钥。
    fn verifying_key() -> VerifyingKey {
        *SigningKey::from_slice(&SCALAR)
            .expect("标量有效")
            .verifying_key()
    }

    /// 由固定的私钥标量构成的 X9.63 私钥：未压缩的公钥点其后是标量。
    fn x963() -> Vec<u8> {
        let point = verifying_key().to_sec1_point(false);
        [point.as_bytes(), &SCALAR].concat()
    }

    /// 由固定的测试身份构成、已取尽初始动作的状态机。
    fn ready() -> Strict<Signer> {
        let signer = Signer::from_x963(CERTIFICATE_BYTES, &x963()).expect("证书与私钥是一套");
        let mut signer = Strict::new(signer);
        assert!(signer.poll_output(Instant::ORIGIN).is_none());
        signer
    }

    /// 向 `signer` 提出一项要求，执行它交出的计算并送回，给出它的答复。
    fn answer(signer: &mut Strict<Signer>, request: Request) -> Notice {
        let now = Instant::ORIGIN;
        signer.handle(now, Input::Above(request));
        let Some(Output::Job(job)) = signer.poll_output(now) else {
            panic!("每项要求都应当交给运行环境计算");
        };
        assert!(signer.poll_output(now).is_none());
        signer.handle(now, Input::Done(job.run()));
        let Some(Output::Above(notice)) = signer.poll_output(now) else {
            panic!("计算送回之后应当答复");
        };
        assert!(signer.poll_output(now).is_none());
        notice
    }

    #[test]
    fn it_gives_the_certificate_and_a_signature_the_matching_key_verifies() {
        let mut signer = ready();

        assert_eq!(
            answer(&mut signer, Request::Certificate),
            Notice::Certificate(Bytes::from_static(CERTIFICATE_BYTES))
        );

        let challenge = Bytes::from_static(&[0x5a; CHALLENGE_LEN]);
        let Notice::Signature(signature) = answer(
            &mut signer,
            Request::Sign {
                challenge: challenge.clone(),
            },
        ) else {
            panic!("请求签名应当得到签名");
        };
        // 签名是裸的 r‖s，各 32 字节。
        assert_eq!(signature.len(), 64);
        let parsed = Signature::from_slice(&signature).expect("是一个签名");
        verifying_key()
            .verify_prehash(&challenge, &parsed)
            .expect("签名由对应的公钥验证通过");
        // 签名是确定的：同一把私钥对同一段挑战签出的始终是同一个签名。
        let expected = "6a2a9933ad6a0b7132c40a30ca715fe6107b867eba88932d9ea501341672e03e\
                        4bae5506003733cbfa869fdfba63a8abeb7b1474acf2913515fc308328811f21";
        let written: String = signature.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(written, expected);
    }

    #[test]
    fn signing_is_deterministic() {
        let mut signer = ready();
        let sign = || Request::Sign {
            challenge: Bytes::from_static(&[7; CHALLENGE_LEN]),
        };
        assert_eq!(answer(&mut signer, sign()), answer(&mut signer, sign()));
    }

    #[test]
    fn a_challenge_that_is_not_a_digest_cannot_be_signed() {
        let mut signer = ready();
        let request = Request::Sign {
            challenge: Bytes::from_static(&[0; CHALLENGE_LEN - 1]),
        };
        assert_eq!(answer(&mut signer, request), Notice::Unavailable);
    }

    #[test]
    fn the_passage_of_time_draws_no_action_and_a_result_is_reported_once() {
        let now = Instant::ORIGIN;
        let mut signer = ready();
        signer.handle(now, Input::Tick);
        assert!(signer.poll_output(now).is_none());
        // 计算送回的结果原样上报一次。
        signer.handle(now, Input::Done(Notice::Unavailable));
        let Some(Output::Above(notice)) = signer.poll_output(now) else {
            panic!("计算送回之后应当上报");
        };
        assert_eq!(notice, Notice::Unavailable);
        assert!(signer.poll_output(now).is_none());
    }

    #[test]
    fn a_key_of_the_wrong_length_or_an_invalid_scalar_or_a_mismatched_point_is_rejected() {
        assert_eq!(
            Signer::from_x963(CERTIFICATE_BYTES, &[0; 96]).err(),
            Some(Invalid::KeyLength)
        );
        // 标量为零不构成私钥。
        let zero_scalar = [verifying_key().to_sec1_point(false).as_bytes(), &[0; 32]].concat();
        assert_eq!(
            Signer::from_x963(CERTIFICATE_BYTES, &zero_scalar).err(),
            Some(Invalid::Key)
        );
        // 公钥点与标量不是一套。
        let mut mismatched = x963();
        mismatched[1] ^= 0xFF;
        assert_eq!(
            Signer::from_x963(CERTIFICATE_BYTES, &mismatched).err(),
            Some(Invalid::Mismatch)
        );
    }

    /// 在临时目录中写出一份身份，返回目录的路径。
    fn written(name: &str, certificate: &[u8], key: &[u8]) -> std::path::PathBuf {
        let directory =
            std::env::temp_dir().join(format!("castlink-mfi-{}-{name}", std::process::id()));
        fs::create_dir_all(&directory).expect("可以建目录");
        fs::write(directory.join(CERTIFICATE), certificate).expect("可以写证书");
        fs::write(directory.join(PRIVATE_KEY), key).expect("可以写私钥");
        directory
    }

    #[test]
    fn an_identity_is_read_from_the_two_files_in_a_directory() {
        let directory = written("ok", CERTIFICATE_BYTES, &x963());
        let mut signer = Strict::new(Signer::from_directory(&directory).expect("可以读取"));
        assert!(signer.poll_output(Instant::ORIGIN).is_none());
        assert_eq!(
            answer(&mut signer, Request::Certificate),
            Notice::Certificate(Bytes::copy_from_slice(CERTIFICATE_BYTES))
        );
        fs::remove_dir_all(directory).expect("可以删除");
    }

    #[test]
    fn a_directory_missing_a_file_an_oversized_file_or_a_bad_key_is_reported() {
        let empty = std::env::temp_dir().join(format!("castlink-mfi-{}-empty", std::process::id()));
        fs::create_dir_all(&empty).expect("可以建目录");
        assert_eq!(
            Signer::from_directory(&empty).err(),
            Some(Load::Unreadable(CERTIFICATE))
        );
        fs::remove_dir_all(&empty).expect("可以删除");

        // 私钥文件过大。
        let big = vec![0u8; (MOST_BYTES + 1) as usize];
        let large = written("large", CERTIFICATE_BYTES, &big);
        assert_eq!(
            Signer::from_directory(&large).err(),
            Some(Load::TooLarge(PRIVATE_KEY))
        );
        fs::remove_dir_all(large).expect("可以删除");

        // 私钥不合要求：错误经 `Load::Invalid` 透出。
        let bad = written("bad", CERTIFICATE_BYTES, &[0; 10]);
        assert_eq!(
            Signer::from_directory(&bad).err(),
            Some(Load::Invalid(Invalid::KeyLength))
        );
        fs::remove_dir_all(bad).expect("可以删除");
    }

    #[test]
    fn the_errors_describe_themselves() {
        // 说明文字覆盖各个分支，不含证书或私钥的内容。
        let mut buffer = Vec::new();
        for invalid in [Invalid::KeyLength, Invalid::Key, Invalid::Mismatch] {
            write!(buffer, "{invalid}").expect("可以写出");
            write!(buffer, "{}", Load::Invalid(invalid)).expect("可以写出");
        }
        write!(buffer, "{}", Load::Unreadable(CERTIFICATE)).expect("可以写出");
        write!(buffer, "{}", Load::TooLarge(PRIVATE_KEY)).expect("可以写出");
        assert!(!buffer.is_empty());
    }

    #[test]
    fn as_a_port_it_answers_each_request_at_once_and_in_the_order_asked() {
        let signer = Signer::from_x963(CERTIFICATE_BYTES, &x963()).expect("证书与私钥是一套");
        let mut port = Attestor::new(signer);
        assert_eq!(port.poll(), None);

        let challenge = Bytes::from_static(&[0x5a; CHALLENGE_LEN]);
        port.request(Request::Sign {
            challenge: challenge.clone(),
        });
        port.request(Request::Certificate);
        // 长度不符的挑战无法签名：该项的答复是无法完成，其后的各项不受影响。
        port.request(Request::Sign {
            challenge: Bytes::from_static(b"short"),
        });
        port.request(Request::Certificate);

        // 与经状态机提出同一项要求得到的答复相同。
        let mut machine = ready();
        let signed = answer(&mut machine, Request::Sign { challenge });
        assert!(matches!(signed, Notice::Signature(_)));
        let certificate = Notice::Certificate(Bytes::from_static(CERTIFICATE_BYTES));
        assert_eq!(port.poll(), Some(signed));
        assert_eq!(port.poll(), Some(certificate.clone()));
        assert_eq!(port.poll(), Some(Notice::Unavailable));
        assert_eq!(port.poll(), Some(certificate));
        assert_eq!(port.poll(), None);

        let mut nothing =
            |lane: std::convert::Infallible, _: usize, _: &mut box_types::Segments| match lane {};
        assert!(!port.pull(&mut nothing));
    }
}
