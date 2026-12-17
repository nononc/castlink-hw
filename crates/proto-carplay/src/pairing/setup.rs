//! 配对（pair-setup），配件一侧。
//!
//! 1. 手机提出配对。
//! 2. 配件应答口令证明中它的公钥与盐（见 [`crate::srp`]）。
//! 3. 手机发送它的公钥与证明。
//! 4. 证明相符时，配件应答自身的证明；双方自此拥有同一把会话密钥。
//! 5. 手机发送一段密文：它的标识、长期公钥，以及它对「派生值、标识、长期公钥」的签名。
//! 6. 签名有效时，配件记录该手机，并应答一段密文：配件的标识、长期公钥与同样方式的签名。
//!
//! 第 5、6 步加密所用的密钥是 HKDF-SHA512(会话密钥, `Pair-Setup-Encrypt-Salt`, `Pair-Setup-Encrypt-Info`)，
//! 随机数分别是 `PS-Msg05`、`PS-Msg06`。签名中的派生值同样由会话密钥派生，手机一侧使用
//! `Pair-Setup-Controller-Sign-Salt` 与 `Pair-Setup-Controller-Sign-Info`，配件一侧使用
//! `Pair-Setup-Accessory-Sign-Salt` 与 `Pair-Setup-Accessory-Sign-Info`。

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem;

use super::{
    kind, reason, refusal, signed_by, step, Identity, Step, Work, Worked, KEY, MAX_ID, SIGNATURE,
};
use crate::crypt::Key;
use crate::srp::{self, Challenge, Session};
use crate::tlv8;

/// 为一次配对新取的随机数。
pub struct Fresh {
    pub salt: [u8; srp::SALT],
    pub secret: [u8; srp::SECRET],
}

/// 第 6 步应答给手机的内容，以及第 5 步中手机给出的内容。
pub struct Exchanged {
    /// 密文。
    pub sealed: Vec<u8>,
    /// 手机的标识与长期公钥。
    pub phone: Paired,
}

/// 完成配对的一方：标识与长期公钥。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paired {
    pub id: Vec<u8>,
    pub key: [u8; KEY],
}

/// 第 5、6 步各由哪一侧生成。
#[derive(Clone, Copy)]
pub(super) enum Side {
    Phone,
    Accessory,
}

impl Side {
    /// 加密所用的随机数，以及签名中派生值的盐与用途。
    fn labels(self) -> (&'static [u8; 8], &'static [u8], &'static [u8]) {
        match self {
            Side::Phone => (
                b"PS-Msg05",
                b"Pair-Setup-Controller-Sign-Salt",
                b"Pair-Setup-Controller-Sign-Info",
            ),
            Side::Accessory => (
                b"PS-Msg06",
                b"Pair-Setup-Accessory-Sign-Salt",
                b"Pair-Setup-Accessory-Sign-Info",
            ),
        }
    }

    /// 本侧签名的内容：派生值、标识、长期公钥。
    fn material(self, session: &Session, id: &[u8], key: &[u8; KEY]) -> Vec<u8> {
        let (_, salt, info) = self.labels();
        let derived = Key::derive(&session.key, salt, info);
        [derived.bytes(), id, key].concat()
    }
}

fn sealing_key(session: &Session) -> Key {
    Key::derive(
        &session.key,
        b"Pair-Setup-Encrypt-Salt",
        b"Pair-Setup-Encrypt-Info",
    )
}

/// 一侧在第 5 或第 6 步中加密的内容：自身的标识、长期公钥与签名。
pub(super) fn sealed_identity(
    session: &Session,
    side: Side,
    identity: &Identity,
) -> Option<Vec<u8>> {
    let public = identity.public();
    let signature = identity.sign(&side.material(session, identity.id(), &public))?;
    let inner = tlv8::serialize(&[
        (kind::IDENTIFIER, identity.id()),
        (kind::PUBLIC_KEY, &public),
        (kind::SIGNATURE, &signature),
    ]);
    let (label, ..) = side.labels();
    sealing_key(session).seal(label, b"", inner)
}

/// 解密 `side` 一侧的密文并验签，给出其标识与长期公钥。
pub(super) fn opened_identity(session: &Session, side: Side, sealed: &[u8]) -> Option<Paired> {
    let (label, ..) = side.labels();
    let plain = sealing_key(session).open(label, b"", sealed)?;
    let values = tlv8::parse(&plain).ok()?;
    let id = values.first(kind::IDENTIFIER)?;
    let key = <[u8; KEY]>::try_from(values.first(kind::PUBLIC_KEY)?).ok()?;
    let signature = <[u8; SIGNATURE]>::try_from(values.first(kind::SIGNATURE)?).ok()?;
    signed_by(&key, &side.material(session, &id, &key), &signature).then_some(Paired { id, key })
}

/// 第 5 步的计算。
pub(super) fn exchange(session: &Session, sealed: &[u8], identity: &Identity) -> Option<Exchanged> {
    let phone =
        opened_identity(session, Side::Phone, sealed).filter(|phone| phone.id.len() <= MAX_ID)?;
    Some(Exchanged {
        sealed: sealed_identity(session, Side::Accessory, identity)?,
        phone,
    })
}

/// 一条连接上配对的进度。
#[derive(Default)]
pub struct Setup {
    stage: Stage,
}

#[derive(Default)]
enum Stage {
    /// 等待第 1 步。上一次配对完成或失败之后也回到此状态。
    #[default]
    Idle,
    /// 第 1 步的计算已交出。
    Challenging,
    /// 第 2 步已应答，等待第 3 步。
    Challenged(Box<Challenge>),
    /// 第 3 步的计算已交出。
    Answering,
    /// 第 4 步已应答，等待第 5 步。
    Agreed(Session),
    /// 第 5 步的计算已交出。
    Exchanging,
}

impl Stage {
    /// 在当前状态下无法继续时，应答中填写的步数。
    fn answers(&self) -> u8 {
        match self {
            Stage::Idle | Stage::Challenging => 2,
            Stage::Challenged(_) | Stage::Answering => 4,
            Stage::Agreed(_) | Stage::Exchanging => 6,
        }
    }

    fn computing(&self) -> bool {
        matches!(
            self,
            Stage::Challenging | Stage::Answering | Stage::Exchanging
        )
    }
}

impl Setup {
    pub fn new() -> Self {
        Setup::default()
    }

    /// 处理一条请求的正文。`fresh` 是为本次配对新取的随机数，每条请求提供一份新的。
    pub fn request(&mut self, body: &[u8], pin: &str, identity: &Identity, fresh: Fresh) -> Step {
        if self.stage.computing() {
            return Step::Reply(refusal(self.stage.answers(), reason::UNKNOWN));
        }
        let stage = mem::take(&mut self.stage);
        let answers = stage.answers();
        match (step(body), stage) {
            (Some((1, _)), _) => {
                self.stage = Stage::Challenging;
                Step::Work(Box::new(Work::Challenge {
                    pin: pin.into(),
                    salt: fresh.salt,
                    secret: fresh.secret,
                }))
            }
            (Some((3, values)), Stage::Challenged(challenge)) => {
                let (Some(public), Some(proof)) =
                    (values.first(kind::PUBLIC_KEY), values.first(kind::PROOF))
                else {
                    return Step::Reply(refusal(4, reason::UNKNOWN));
                };
                self.stage = Stage::Answering;
                Step::Work(Box::new(Work::Answer {
                    challenge,
                    public,
                    proof,
                }))
            }
            (Some((5, values)), Stage::Agreed(session)) => {
                let Some(sealed) = values.first(kind::ENCRYPTED) else {
                    return Step::Reply(refusal(6, reason::UNKNOWN));
                };
                self.stage = Stage::Exchanging;
                Step::Work(Box::new(Work::Exchange {
                    session,
                    sealed,
                    identity: identity.clone(),
                }))
            }
            _ => Step::Reply(refusal(answers, reason::UNKNOWN)),
        }
    }

    /// 交出的计算已完成。给出应答的正文；配对完成时另有该手机的标识与长期公钥。
    /// 不是正在等待的结果时没有应答。
    pub fn worked(&mut self, worked: Worked) -> Option<(Vec<u8>, Option<Paired>)> {
        match (&self.stage, worked) {
            (Stage::Challenging, Worked::Challenge(challenge)) => {
                let reply = tlv8::serialize(&[
                    (kind::STATE, &[2]),
                    (kind::PUBLIC_KEY, &challenge.public()),
                    (kind::SALT, &challenge.salt()),
                ]);
                self.stage = Stage::Challenged(challenge);
                Some((reply, None))
            }
            (Stage::Answering, Worked::Answer(Ok(session))) => {
                let reply = tlv8::serialize(&[
                    (kind::STATE, &[4]),
                    (kind::PROOF, &session.accessory_proof),
                ]);
                self.stage = Stage::Agreed(session);
                Some((reply, None))
            }
            (Stage::Answering, Worked::Answer(Err(_))) => {
                self.stage = Stage::Idle;
                Some((refusal(4, reason::AUTHENTICATION), None))
            }
            (Stage::Exchanging, Worked::Exchange(exchanged)) => {
                self.stage = Stage::Idle;
                Some(match exchanged {
                    Some(exchanged) => (
                        tlv8::serialize(&[
                            (kind::STATE, &[6]),
                            (kind::ENCRYPTED, &exchanged.sealed),
                        ]),
                        Some(exchanged.phone),
                    ),
                    None => (refusal(6, reason::AUTHENTICATION), None),
                })
            }
            _ => None,
        }
    }
}
