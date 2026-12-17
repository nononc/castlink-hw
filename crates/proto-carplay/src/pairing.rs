//! 配对与验证。
//!
//! 手机首次接入时先配对（pair-setup，六步）：前四步用口令向配件证明身份，双方计算出一把会话密钥；
//! 后两步在该密钥下交换各自的长期公钥。配对完成之后，每次接入只做验证（pair-verify，四步）：双方各取一把
//! 临时密钥计算出共享值，再用长期密钥对两把临时公钥签名。此后各条流的密钥均由该共享值派生。
//!
//! 奇数步是手机的请求，偶数步是配件的应答，正文均为 TLV8，其中一项是步数。配件无法继续时，应答中是
//! 步数与原因两项。第 1 步无论何时到来都从头开始：进行到中途、未能完成、已经完成之后均如此。
//!
//! 公钥运算不在状态机内执行：处理请求得到的是一次计算（[`Work`]），交给运行环境执行，结果送回之后才有应答。
//! 计算尚未返回时不应再送入请求；若送入，则应答一个错误，正在等待的计算不受影响。
//!
//! 配件的长期身份（[`Identity`]）与已配对的手机（[`Phones`]）须保留到下一次上电：二者各有保存所用的格式
//! （`encode`、`decode`）及其版本。配件的身份在首次使用时生成（[`Identity::generate`]），此后不变；
//! 更换身份之后，已配对的手机无法通过验证，须重新配对。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayPairing/` 与 `Sources/Protocols/CarPlayCrypto/` 写成，
//! 见仓库根目录的 `THIRD_PARTY_NOTICES.md`。

pub mod phone;
pub mod setup;
pub mod verify;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use box_types::Job;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroize;

use crate::srp::{self, Challenge, Refused, Session};
use crate::tlv8;

/// 公钥的字节数：长期公钥（Ed25519）与临时公钥（X25519）相同。
pub const KEY: usize = 32;
/// 签名的字节数。
pub const SIGNATURE: usize = 64;
/// 手机标识的字节数上限：须能放入一项 TLV。
pub const MAX_ID: usize = 255;
/// 记录的手机数量上限。再配对一部时，最久未接入的一部被移除。
pub const MAX_PHONES: usize = 16;

/// 正文中各项的类型。
mod kind {
    pub const METHOD: u8 = 0x00;
    pub const IDENTIFIER: u8 = 0x01;
    pub const SALT: u8 = 0x02;
    pub const PUBLIC_KEY: u8 = 0x03;
    pub const PROOF: u8 = 0x04;
    pub const ENCRYPTED: u8 = 0x05;
    pub const STATE: u8 = 0x06;
    pub const ERROR: u8 = 0x07;
    pub const SIGNATURE: u8 = 0x0A;
}

/// 配件无法继续时应答给手机的原因。
mod reason {
    /// 请求格式不符，或不应在当前阶段出现。
    pub const UNKNOWN: u8 = 0x01;
    /// 口令、签名或密文不符。
    pub const AUTHENTICATION: u8 = 0x02;
}

/// 本侧的长期身份：标识，以及签名所用的 Ed25519 密钥。
#[derive(Clone)]
pub struct Identity {
    id: Vec<u8>,
    key: SigningKey,
}

impl Identity {
    /// `secret` 是 Ed25519 的 32 字节私钥。
    pub fn new(id: &[u8], secret: [u8; KEY]) -> Self {
        Identity {
            id: id.to_vec(),
            key: SigningKey::from_bytes(&secret),
        }
    }

    /// 保存所用格式的版本。
    pub const VERSION: u16 = 1;

    /// 由随机字节生成一份新的身份：`id` 写成 UUID 的文本形式（第 4 版，字母大写）作为标识，`secret` 是私钥。
    pub fn generate(id: [u8; 16], secret: [u8; KEY]) -> Self {
        // 第 4 版的 UUID 中，版本占 4 位，变体占 2 位，其余各位随机。
        let random = u128::from_be_bytes(id);
        let value = random & !(0xF << 76) & !(0x3 << 62) | 0x4 << 76 | 0x2 << 62;
        let text = format!(
            "{:08X}-{:04X}-{:04X}-{:04X}-{:012X}",
            value >> 96,
            value >> 80 & 0xFFFF,
            value >> 64 & 0xFFFF,
            value >> 48 & 0xFFFF,
            value & 0xFFFF_FFFF_FFFF
        );
        Identity::new(text.as_bytes(), secret)
    }

    /// 编码为保存所用的格式：私钥，其后是标识。
    pub fn encode(&self) -> Vec<u8> {
        [self.key.to_bytes().as_slice(), &self.id].concat()
    }

    /// 由保存的内容解码。版本无法识别，或内容不足一把私钥的长度时没有。
    pub fn decode(version: u16, content: &[u8]) -> Option<Identity> {
        let (secret, id) = content.split_first_chunk::<KEY>()?;
        (version == Self::VERSION).then(|| Identity::new(id, *secret))
    }

    pub fn id(&self) -> &[u8] {
        &self.id
    }

    /// 长期公钥。
    pub fn public(&self) -> [u8; KEY] {
        self.key.verifying_key().to_bytes()
    }

    fn sign(&self, material: &[u8]) -> Option<[u8; SIGNATURE]> {
        let signature = self.key.try_sign(material).ok()?;
        Some(signature.to_bytes())
    }
}

/// `signature` 是否为 `key` 的持有者对 `material` 的签名。
fn signed_by(key: &[u8; KEY], material: &[u8], signature: &[u8; SIGNATURE]) -> bool {
    VerifyingKey::from_bytes(key).is_ok_and(|key| {
        key.verify_strict(material, &Signature::from_bytes(signature))
            .is_ok()
    })
}

/// 已配对的手机：标识与长期公钥。最久未接入的排在最前。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Phones {
    known: Vec<(Vec<u8>, [u8; KEY])>,
}

impl Phones {
    pub fn new() -> Self {
        Phones::default()
    }

    /// 该手机的长期公钥。
    pub fn key(&self, id: &[u8]) -> Option<[u8; KEY]> {
        let (_, key) = self.known.iter().find(|(known, _)| known == id)?;
        Some(*key)
    }

    /// 记录一部刚完成配对的手机，排到最后。已有记录的更新为该公钥；记录已满时，移除排在最前的一部。
    pub fn remember(&mut self, id: &[u8], key: [u8; KEY]) {
        self.known.retain(|(known, _)| known != id);
        if self.known.len() >= MAX_PHONES {
            self.known.remove(0);
        }
        self.known.push((id.to_vec(), key));
    }

    /// 该手机刚通过验证：排到最后。没有记录的不处理。
    pub fn seen(&mut self, id: &[u8]) {
        if let Some(key) = self.key(id) {
            self.remember(id, key);
        }
    }

    /// 记录的各部手机，最久未接入的在前。
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8; KEY])> {
        self.known.iter().map(|(id, key)| (id.as_slice(), key))
    }

    /// 保存所用格式的版本。
    pub const VERSION: u16 = 1;

    /// 编码为保存所用的格式（TLV8）：每部手机依次为标识一项、长期公钥一项，最久未接入的在前。
    pub fn encode(&self) -> Vec<u8> {
        let items: Vec<(u8, &[u8])> = self
            .iter()
            .flat_map(|(id, key)| [(kind::IDENTIFIER, id), (kind::PUBLIC_KEY, key.as_slice())])
            .collect();
        tlv8::serialize(&items)
    }

    /// 由保存的内容解码。版本无法识别，各项不是标识与长期公钥交替出现，公钥的长度不符，标识重复，
    /// 或手机的数量超出上限时没有。
    pub fn decode(version: u16, content: &[u8]) -> Option<Phones> {
        let mut items = tlv8::parse(content).ok()?;
        let mut phones = Phones::new();
        let mut count = 0;
        while let Some(id) = items.next() {
            let ((kind::IDENTIFIER, id), (kind::PUBLIC_KEY, key)) = (id, items.next()?) else {
                return None;
            };
            phones.remember(&id, key.try_into().ok()?);
            count += 1;
        }
        // 标识重复或数量超出上限时，记录下来的少于读到的。
        (version == Self::VERSION && phones.known.len() == count).then_some(phones)
    }
}

/// 验证得到的共享值，各条流的密钥由它派生。使用完毕后清零。
pub struct Shared([u8; KEY]);

impl Shared {
    pub fn as_bytes(&self) -> &[u8; KEY] {
        &self.0
    }
}

#[cfg(test)]
impl Shared {
    /// 用例中预置的共享值。
    pub(crate) fn of(bytes: [u8; KEY]) -> Self {
        Shared(bytes)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// 处理一条请求的结果：可以立即给出应答的正文，或须先执行一次计算。
pub enum Step {
    Reply(Vec<u8>),
    Work(Box<Work>),
}

/// 配对与验证中交给运行环境执行的计算。
pub enum Work {
    /// 配对第 1 步：由口令计算验证值与配件的公钥。
    Challenge {
        pin: String,
        salt: [u8; srp::SALT],
        secret: [u8; srp::SECRET],
    },
    /// 配对第 3 步：核对手机的公钥与证明。
    Answer {
        challenge: Box<Challenge>,
        public: Vec<u8>,
        proof: Vec<u8>,
    },
    /// 配对第 5 步：解密手机的长期公钥并验签，再加密配件自身的长期公钥。
    Exchange {
        session: Session,
        sealed: Vec<u8>,
        identity: Identity,
    },
    /// 验证第 1 步：取临时密钥，计算共享值，签名。
    Respond {
        secret: [u8; KEY],
        phone: [u8; KEY],
        identity: Identity,
    },
    /// 验证第 3 步：解密手机的标识并验签。
    Check {
        shared: Shared,
        phone: [u8; KEY],
        accessory: [u8; KEY],
        sealed: Vec<u8>,
        known: Phones,
    },
}

/// 各种 [`Work`] 的结果。
pub enum Worked {
    Challenge(Box<Challenge>),
    Answer(Result<Session, Refused>),
    Exchange(Option<setup::Exchanged>),
    Respond(Option<verify::Responded>),
    Check(Option<verify::Verified>),
}

impl Job for Work {
    type Done = Worked;

    fn run(self) -> Worked {
        match self {
            Work::Challenge { pin, salt, secret } => {
                Worked::Challenge(Box::new(Challenge::new(&pin, salt, secret)))
            }
            Work::Answer {
                challenge,
                public,
                proof,
            } => Worked::Answer(challenge.answer(&public, &proof)),
            Work::Exchange {
                session,
                sealed,
                identity,
            } => Worked::Exchange(setup::exchange(&session, &sealed, &identity)),
            Work::Respond {
                secret,
                phone,
                identity,
            } => Worked::Respond(verify::respond(secret, phone, &identity)),
            Work::Check {
                shared,
                phone,
                accessory,
                sealed,
                known,
            } => Worked::Check(verify::check(shared, phone, accessory, &sealed, &known)),
        }
    }
}

/// 一条请求或应答的步数及其各项。正文格式不符、没有步数、步数不是一个字节时没有。
fn step(body: &[u8]) -> Option<(u8, tlv8::Values<'_>)> {
    let values = tlv8::parse(body).ok()?;
    match values.first(kind::STATE)?.as_slice() {
        [state] => Some((*state, values)),
        _ => None,
    }
}

/// 无法继续时的应答：步数与原因。
fn refusal(state: u8, reason: u8) -> Vec<u8> {
    tlv8::serialize(&[(kind::STATE, &[state]), (kind::ERROR, &[reason])])
}
