//! 配对与验证，手机一侧。供仿真与用例使用：各步的计算立即执行，不交出。

use alloc::string::String;
use alloc::vec::Vec;

use x25519_dalek::{PublicKey, StaticSecret};

use super::setup::{opened_identity, sealed_identity, Paired, Side};
use super::verify::{agree, opened_proof, sealed_proof};
use super::{kind, step, Identity, Shared, KEY};
use crate::srp::{self, Session};
use crate::tlv8;

/// 一条应答是否表示「该步成功」：步数相符，且没有原因一项。
pub fn accepted(reply: &[u8], state: u8) -> bool {
    step(reply)
        .is_some_and(|(replied, values)| replied == state && values.first(kind::ERROR).is_none())
}

/// 手机一侧的一次配对。
pub struct Setup {
    identity: Identity,
    pin: String,
    secret: [u8; srp::SECRET],
    session: Option<Session>,
}

impl Setup {
    /// `secret` 是为本次配对新取的随机数。
    pub fn new(identity: Identity, pin: &str, secret: [u8; srp::SECRET]) -> Self {
        Setup {
            identity,
            pin: pin.into(),
            secret,
            session: None,
        }
    }

    /// 第 1 步的正文。
    pub fn first(&self) -> Vec<u8> {
        tlv8::serialize(&[(kind::STATE, &[1]), (kind::METHOD, &[0])])
    }

    /// 由第 2 步的应答得出第 3 步的正文。
    pub fn third(&mut self, second: &[u8]) -> Option<Vec<u8>> {
        let (2, values) = step(second)? else {
            return None;
        };
        let response = srp::respond(
            &self.pin,
            &values.first(kind::SALT)?,
            &values.first(kind::PUBLIC_KEY)?,
            self.secret,
        )?;
        let third = tlv8::serialize(&[
            (kind::STATE, &[3]),
            (kind::PUBLIC_KEY, &response.public),
            (kind::PROOF, &response.session.phone_proof),
        ]);
        self.session = Some(response.session);
        Some(third)
    }

    /// 由第 4 步的应答得出第 5 步的正文。配件的证明不符时没有：配件不知道口令。
    pub fn fifth(&self, fourth: &[u8]) -> Option<Vec<u8>> {
        let session = self.session.as_ref()?;
        let (4, values) = step(fourth)? else {
            return None;
        };
        if values.first(kind::PROOF)? != session.accessory_proof {
            return None;
        }
        let sealed = sealed_identity(session, Side::Phone, &self.identity)?;
        Some(tlv8::serialize(&[
            (kind::STATE, &[5]),
            (kind::ENCRYPTED, &sealed),
        ]))
    }

    /// 由第 6 步的应答得出配件的标识与长期公钥。
    pub fn sixth(&self, sixth: &[u8]) -> Option<Paired> {
        let (6, values) = step(sixth)? else {
            return None;
        };
        opened_identity(
            self.session.as_ref()?,
            Side::Accessory,
            &values.first(kind::ENCRYPTED)?,
        )
    }
}

/// 手机一侧的一次验证。
pub struct Verify {
    identity: Identity,
    accessory: [u8; KEY],
    secret: StaticSecret,
}

impl Verify {
    /// `accessory` 是配对时记录的配件长期公钥，`secret` 是为本次验证新取的随机数。
    pub fn new(identity: Identity, accessory: [u8; KEY], secret: [u8; KEY]) -> Self {
        Verify {
            identity,
            accessory,
            secret: StaticSecret::from(secret),
        }
    }

    fn public(&self) -> [u8; KEY] {
        PublicKey::from(&self.secret).to_bytes()
    }

    /// 第 1 步的正文。
    pub fn first(&self) -> Vec<u8> {
        tlv8::serialize(&[(kind::STATE, &[1]), (kind::PUBLIC_KEY, &self.public())])
    }

    /// 由第 2 步的应答得出第 3 步的正文与共享值。配件的签名不是由配对时记录的长期密钥生成时没有。
    pub fn third(&self, second: &[u8]) -> Option<(Vec<u8>, Shared)> {
        let (2, values) = step(second)? else {
            return None;
        };
        let accessory = <[u8; KEY]>::try_from(values.first(kind::PUBLIC_KEY)?).ok()?;
        let shared = agree(&self.secret, &accessory)?;
        let public = self.public();
        opened_proof(
            &shared,
            b"PV-Msg02",
            &values.first(kind::ENCRYPTED)?,
            &accessory,
            &public,
            |_| Some(self.accessory),
        )?;
        let sealed = sealed_proof(&shared, b"PV-Msg03", &self.identity, &public, &accessory)?;
        let third = tlv8::serialize(&[(kind::STATE, &[3]), (kind::ENCRYPTED, &sealed)]);
        Some((third, shared))
    }
}
