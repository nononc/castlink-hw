//! 验证（pair-verify），配件一侧。
//!
//! 1. 手机给出它的临时公钥。
//! 2. 配件取一把临时密钥，应答临时公钥，以及在由共享值派生的密钥下加密的一段：配件的标识，
//!    以及配件的长期密钥对「配件临时公钥、配件标识、手机临时公钥」的签名。
//! 3. 手机发送在同一把密钥下加密的一段：手机的标识，以及它的长期密钥对「手机临时公钥、手机标识、
//!    配件临时公钥」的签名。
//! 4. 配件有该手机的配对记录且签名有效时，应答一个只有步数的应答。
//!
//! 加密所用的密钥是 HKDF-SHA512(共享值, `Pair-Verify-Encrypt-Salt`, `Pair-Verify-Encrypt-Info`)，
//! 第 2、3 步的随机数分别是 `PV-Msg02`、`PV-Msg03`。

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem;

use x25519_dalek::{PublicKey, StaticSecret};

use super::{
    kind, reason, refusal, signed_by, step, Identity, Phones, Shared, Step, Work, Worked, KEY,
    SIGNATURE,
};
use crate::crypt::Key;
use crate::tlv8;

/// 第 2 步应答给手机的内容，以及等待第 3 步期间需要保存的共享值。
pub struct Responded {
    /// 配件的临时公钥。
    pub public: [u8; KEY],
    pub shared: Shared,
    /// 密文。
    pub sealed: Vec<u8>,
}

/// 验证通过。
pub struct Verified {
    pub shared: Shared,
    /// 手机的标识。
    pub phone: Vec<u8>,
}

fn session_key(shared: &Shared) -> Key {
    Key::derive(
        shared.as_bytes(),
        b"Pair-Verify-Encrypt-Salt",
        b"Pair-Verify-Encrypt-Info",
    )
}

/// 一侧在第 2 或第 3 步中加密的内容：自身的标识，以及长期密钥对
/// 「自身的临时公钥、自身的标识、对方的临时公钥」的签名。
pub(super) fn sealed_proof(
    shared: &Shared,
    label: &[u8; 8],
    identity: &Identity,
    own: &[u8; KEY],
    other: &[u8; KEY],
) -> Option<Vec<u8>> {
    let signature = identity.sign(&[own, identity.id(), other].concat())?;
    let inner = tlv8::serialize(&[
        (kind::IDENTIFIER, identity.id()),
        (kind::SIGNATURE, &signature),
    ]);
    session_key(shared).seal(label, b"", inner)
}

/// 解密对方的密文并验签，给出对方的标识。`signer`、`other` 分别是签名一侧与另一侧的临时公钥，
/// `key_of` 按标识查找长期公钥。
pub(super) fn opened_proof(
    shared: &Shared,
    label: &[u8; 8],
    sealed: &[u8],
    signer: &[u8; KEY],
    other: &[u8; KEY],
    key_of: impl FnOnce(&[u8]) -> Option<[u8; KEY]>,
) -> Option<Vec<u8>> {
    let plain = session_key(shared).open(label, b"", sealed)?;
    let values = tlv8::parse(&plain).ok()?;
    let id = values.first(kind::IDENTIFIER)?;
    let signature = <[u8; SIGNATURE]>::try_from(values.first(kind::SIGNATURE)?).ok()?;
    let key = key_of(&id)?;
    signed_by(&key, &[signer, id.as_slice(), other].concat(), &signature).then_some(id)
}

/// 由自身的临时私钥与对方的临时公钥计算共享值。对方的公钥无法得出有效的共享值（全零）时没有。
pub(super) fn agree(secret: &StaticSecret, other: &[u8; KEY]) -> Option<Shared> {
    let agreed = secret.diffie_hellman(&PublicKey::from(*other));
    agreed.was_contributory().then(|| Shared(agreed.to_bytes()))
}

/// 第 1 步的计算。
pub(super) fn respond(
    secret: [u8; KEY],
    phone: [u8; KEY],
    identity: &Identity,
) -> Option<Responded> {
    let secret = StaticSecret::from(secret);
    let public = PublicKey::from(&secret).to_bytes();
    let shared = agree(&secret, &phone)?;
    let sealed = sealed_proof(&shared, b"PV-Msg02", identity, &public, &phone)?;
    Some(Responded {
        public,
        shared,
        sealed,
    })
}

/// 第 3 步的计算。`phone`、`accessory` 是双方的临时公钥。
pub(super) fn check(
    shared: Shared,
    phone: [u8; KEY],
    accessory: [u8; KEY],
    sealed: &[u8],
    known: &Phones,
) -> Option<Verified> {
    let phone = opened_proof(&shared, b"PV-Msg03", sealed, &phone, &accessory, |id| {
        known.key(id)
    })?;
    Some(Verified { shared, phone })
}

/// 一条连接上验证的进度。
#[derive(Default)]
pub struct Verify {
    stage: Stage,
}

#[derive(Default)]
enum Stage {
    /// 等待第 1 步。上一次验证完成或失败之后也回到此状态。
    #[default]
    Idle,
    /// 第 1 步的计算已交出。
    Responding { phone: [u8; KEY] },
    /// 第 2 步已应答，等待第 3 步。
    Responded {
        phone: [u8; KEY],
        accessory: [u8; KEY],
        shared: Shared,
    },
    /// 第 3 步的计算已交出。
    Checking,
}

impl Stage {
    /// 在当前状态下无法继续时，应答中填写的步数。
    fn answers(&self) -> u8 {
        match self {
            Stage::Idle | Stage::Responding { .. } => 2,
            Stage::Responded { .. } | Stage::Checking => 4,
        }
    }
}

impl Verify {
    pub fn new() -> Self {
        Verify::default()
    }

    /// 处理一条请求的正文。`fresh` 是为本次验证新取的随机数，每条请求提供一份新的。
    pub fn request(
        &mut self,
        body: &[u8],
        identity: &Identity,
        known: &Phones,
        fresh: [u8; KEY],
    ) -> Step {
        if matches!(self.stage, Stage::Responding { .. } | Stage::Checking) {
            return Step::Reply(refusal(self.stage.answers(), reason::UNKNOWN));
        }
        let stage = mem::take(&mut self.stage);
        let answers = stage.answers();
        match (step(body), stage) {
            (Some((1, values)), _) => {
                let key = values.first(kind::PUBLIC_KEY);
                let Some(phone) = key.and_then(|key| <[u8; KEY]>::try_from(key).ok()) else {
                    return Step::Reply(refusal(2, reason::UNKNOWN));
                };
                self.stage = Stage::Responding { phone };
                Step::Work(Box::new(Work::Respond {
                    secret: fresh,
                    phone,
                    identity: identity.clone(),
                }))
            }
            (
                Some((3, values)),
                Stage::Responded {
                    phone,
                    accessory,
                    shared,
                },
            ) => {
                let Some(sealed) = values.first(kind::ENCRYPTED) else {
                    return Step::Reply(refusal(4, reason::UNKNOWN));
                };
                self.stage = Stage::Checking;
                Step::Work(Box::new(Work::Check {
                    shared,
                    phone,
                    accessory,
                    sealed,
                    known: known.clone(),
                }))
            }
            _ => Step::Reply(refusal(answers, reason::UNKNOWN)),
        }
    }

    /// 交出的计算已完成。给出应答的正文；验证通过时另有共享值与手机的标识。
    /// 不是正在等待的结果时没有应答。
    pub fn worked(&mut self, worked: Worked) -> Option<(Vec<u8>, Option<Verified>)> {
        match (&self.stage, worked) {
            (Stage::Responding { phone }, Worked::Respond(responded)) => {
                let phone = *phone;
                let Some(responded) = responded else {
                    self.stage = Stage::Idle;
                    return Some((refusal(2, reason::AUTHENTICATION), None));
                };
                let reply = tlv8::serialize(&[
                    (kind::STATE, &[2]),
                    (kind::PUBLIC_KEY, &responded.public),
                    (kind::ENCRYPTED, &responded.sealed),
                ]);
                self.stage = Stage::Responded {
                    phone,
                    accessory: responded.public,
                    shared: responded.shared,
                };
                Some((reply, None))
            }
            (Stage::Checking, Worked::Check(verified)) => {
                self.stage = Stage::Idle;
                Some(match verified {
                    Some(verified) => (tlv8::serialize(&[(kind::STATE, &[4])]), Some(verified)),
                    None => (refusal(4, reason::AUTHENTICATION), None),
                })
            }
            _ => None,
        }
    }
}
