//! 配对与验证：各步的正文与另一个实现逐字节对照，以及次序、重新开始、各种无法继续的情形。
//!
//! 对照值不是由此处的实现生成的，与 CastLink 的用例出自同一批：在手机一侧另行计算的各步正文。
//! 其中的密钥与标识均为虚构。配件的签名不逐字节比较，而是核对签名之前的每个字节，再用对照值中
//! 被签名的内容验证签名。

mod support;

use box_types::Job;
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::ChaCha20Poly1305;
use ed25519_dalek::{Signature, VerifyingKey};
use proto_carplay::pairing::setup::{Fresh, Paired, Setup};
use proto_carplay::pairing::verify::{Verified, Verify};
use proto_carplay::pairing::{phone, Identity, Phones, Step, Work, Worked, MAX_ID, MAX_PHONES};
use proto_carplay::srp::{Challenge, Session};
use proto_carplay::tlv8;
use support::{counting, hex};

const ACCESSORY_ID: &[u8] = b"4D0B9C6E-3A7F-4E21-9B5D-6C2A1F0E8D33";
const PHONE_ID: &[u8] = b"9A6F1C0E-7B2D-4F3A-8E15-0D4C6B7A2E91";
const ACCESSORY_KEY: &str = "29acbae141bccaf0b22e1a94d34d0bc7361e526d0bfe12c89794bc9322966dd7";
const PHONE_KEY: &str = "2543b92ff1095511476adc8369db6ddc933665a11978dda1404ee1066ca9559d";
const PIN: &str = "3939";

fn key(text: &str) -> [u8; 32] {
    hex(text).try_into().expect("32 字节")
}

/// 对照值中的配件：签名所用的私钥是自 0x20 起的 32 个字节。
fn accessory() -> Identity {
    Identity::new(ACCESSORY_ID, counting(0x20))
}

/// 对照值之外，此处自行构造的一部手机。
fn own_phone() -> Identity {
    Identity::new(b"own phone", counting(0x60))
}

fn knowing(phones: &[&Identity]) -> Phones {
    let mut known = Phones::new();
    for phone in phones {
        known.remember(phone.id(), phone.public());
    }
    known
}

/// 用给定的密钥与标签另行解密「密文加校验值」。
fn open(key: &[u8], label: &[u8; 8], sealed: &[u8]) -> Vec<u8> {
    let cipher = ChaCha20Poly1305::new_from_slice(key).expect("32 字节的密钥");
    let mut nonce = [0; 12];
    nonce[4..].copy_from_slice(label);
    let (body, tag) = sealed.split_last_chunk::<16>().expect("长度足以容纳校验值");
    let mut plain = body.to_vec();
    cipher
        .decrypt_inout_detached(
            &nonce.into(),
            b"",
            plain.as_mut_slice().into(),
            &(*tag).into(),
        )
        .expect("可以解密");
    plain
}

fn signed(signer: &str, material: &[u8], signature: &[u8]) -> bool {
    let signer = VerifyingKey::from_bytes(&key(signer)).expect("公钥");
    let signature = Signature::from_slice(signature).expect("64 字节");
    signer.verify_strict(material, &signature).is_ok()
}

/// 应答中的步数与原因。
fn refused(reply: &[u8]) -> Option<(u8, u8)> {
    let values = tlv8::parse(reply).ok()?;
    let (state, reason) = (values.first(0x06)?, values.first(0x07)?);
    (values.count() == 2).then_some((state[0], reason[0]))
}

fn work(step: Step) -> Box<Work> {
    match step {
        Step::Work(work) => work,
        Step::Reply(reply) => panic!("立即给出了应答 {reply:02x?}"),
    }
}

fn reply(step: Step) -> Vec<u8> {
    match step {
        Step::Reply(reply) => reply,
        Step::Work(_) => panic!("交出了一次计算"),
    }
}

/// 配件一侧的验证，交出的计算立即执行。
struct Verifying {
    verify: Verify,
    identity: Identity,
    known: Phones,
    /// 下一条请求所用的随机数。
    fresh: [u8; 32],
}

impl Verifying {
    fn new(known: Phones) -> Self {
        Verifying {
            verify: Verify::new(),
            identity: accessory(),
            known,
            fresh: counting(0x01),
        }
    }

    fn request(&mut self, body: &[u8]) -> Step {
        self.verify
            .request(body, &self.identity, &self.known, self.fresh)
    }

    fn step(&mut self, body: &[u8]) -> (Vec<u8>, Option<Verified>) {
        match self.request(body) {
            Step::Reply(reply) => (reply, None),
            Step::Work(work) => self.verify.worked(work.run()).expect("正在等待该结果"),
        }
    }

    fn says(&mut self, body: &[u8]) -> Vec<u8> {
        self.step(body).0
    }
}

// 对照值：验证的四步。配件的临时私钥是自 0x01 起的 32 个字节。
const VERIFY_1: &str = "0601010320244fe3b963e899dd295baffce248d3530f3a9a7479ba063002680ebfe7adad49";
const VERIFY_2_BEFORE_CIPHERTEXT: &str =
    "060102032007a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c0578";
const VERIFY_KEY: &str = "61c20cb58f65758656b31671f340c10cb2d53b83d2f3c2df814fe178080b9ca3";
const VERIFY_2_PLAIN_BEFORE_SIGNATURE: &str =
    "012434443042394336452d334137462d344532312d394235442d3643324131463045384433330a40";
const VERIFY_2_SIGNED: &str = "\
    07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c34443042394336452d334137\
    462d344532312d394235442d364332413146304538443333244fe3b963e899dd295baffce248d3530f3a9a74\
    79ba063002680ebfe7adad49";
const VERIFY_3: &str = "\
    06010305786924c4ad933adce917d8296c7b4c78b27d88e0f50e3970703b06122dfe8d982b09b07d23b8c60e\
    c1c87d9aee73a6dd608aca5c3619296ac95ea87b222eefb2b6f9328b2867fdf1154d85bbe26285b594822156\
    75ae1258b0c5c541727f995cb0caf46e859a7186df33ec2ea1a7fbb97b036d7d83bb269c24";
const VERIFY_3_KEYS_SWAPPED: &str = "\
    06010305786924c4ad933adce917d8296c7b4c78b27d88e0f50e3970703b06122dfe8d982b09b07d23b8c60e\
    c1b575fe6d1287e5e58ae5a2b1563451252788adde6eaf96539f71e54f0b50e704f5aa3e9341891f8e30c099\
    204fce9d045b369387e5fc004d17b28c4cf85ad7dede322d14b97815ffeb5afcf206fda43a";
const SHARED: &str = "f14f39609e38389ffdbbd30e7f789ef10ba2d111f891063485de45fcb2700f58";

fn reference_phones() -> Phones {
    let mut known = Phones::new();
    known.remember(PHONE_ID, key(PHONE_KEY));
    known
}

#[test]
fn the_limits_are_fixed() {
    assert_eq!(MAX_ID, 255);
    assert_eq!(MAX_PHONES, 16);
}

#[test]
fn the_identity_s_public_key_is_the_one_computed_elsewhere() {
    assert_eq!(accessory().public(), key(ACCESSORY_KEY));
    assert_eq!(accessory().id(), ACCESSORY_ID);
}

#[test]
fn the_second_verify_step_is_laid_out_the_way_another_implementation_expects() {
    let mut accessory = Verifying::new(reference_phones());

    let second = accessory.says(&hex(VERIFY_1));

    let before = hex(VERIFY_2_BEFORE_CIPHERTEXT);
    assert_eq!(second[..before.len()], before);
    let plain = open(&hex(VERIFY_KEY), b"PV-Msg02", &second[before.len()..]);
    let before_signature = hex(VERIFY_2_PLAIN_BEFORE_SIGNATURE);
    assert_eq!(plain.len(), before_signature.len() + 64);
    assert_eq!(plain[..before_signature.len()], before_signature);
    assert!(signed(
        ACCESSORY_KEY,
        &hex(VERIFY_2_SIGNED),
        &plain[before_signature.len()..]
    ));
}

#[test]
fn a_third_verify_step_built_by_another_implementation_is_accepted() {
    let mut accessory = Verifying::new(reference_phones());
    accessory.says(&hex(VERIFY_1));

    let (fourth, verified) = accessory.step(&hex(VERIFY_3));

    assert_eq!(fourth, hex("060104"));
    let verified = verified.expect("验证通过");
    assert_eq!(verified.shared.as_bytes().to_vec(), hex(SHARED));
    assert_eq!(verified.phone, PHONE_ID);
}

#[test]
fn a_third_step_signed_over_the_two_keys_in_the_wrong_order_is_refused() {
    let mut accessory = Verifying::new(reference_phones());
    accessory.says(&hex(VERIFY_1));

    let (fourth, verified) = accessory.step(&hex(VERIFY_3_KEYS_SWAPPED));

    assert_eq!(refused(&fourth), Some((4, 2)));
    assert!(verified.is_none());
}

/// 此处自行构造的手机与配件完成一次验证，给出两侧各自的共享值。
fn verified_with(phone: &phone::Verify, accessory: &mut Verifying) -> Option<Verified> {
    let second = accessory.says(&phone.first());
    let (third, shared) = phone.third(&second)?;
    let (fourth, verified) = accessory.step(&third);
    let verified = verified?;
    assert!(phone::accepted(&fourth, 4));
    assert_eq!(verified.shared.as_bytes(), shared.as_bytes());
    Some(verified)
}

#[test]
fn a_paired_phone_and_the_accessory_arrive_at_the_same_shared_secret() {
    let mut accessory = Verifying::new(knowing(&[&own_phone()]));
    let phone = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA0));

    let verified = verified_with(&phone, &mut accessory).expect("已配对");

    assert_eq!(verified.phone, b"own phone");
    assert_ne!(verified.shared.as_bytes(), &[0; 32]);
}

#[test]
fn every_verification_has_its_own_shared_secret() {
    let mut accessory = Verifying::new(knowing(&[&own_phone()]));
    let phone = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA0));
    let first = verified_with(&phone, &mut accessory).expect("已配对");

    accessory.fresh = counting(0x02);
    let again = verified_with(&phone, &mut accessory).expect("已配对");
    assert_ne!(first.shared.as_bytes(), again.shared.as_bytes());

    let other = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA1));
    let third = verified_with(&other, &mut accessory).expect("已配对");
    assert_ne!(again.shared.as_bytes(), third.shared.as_bytes());
}

#[test]
fn a_phone_that_was_never_paired_is_refused() {
    let mut accessory = Verifying::new(reference_phones());
    let phone = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA0));
    let second = accessory.says(&phone.first());
    let (third, _) = phone.third(&second).expect("配件的签名有效");

    let (fourth, verified) = accessory.step(&third);

    assert_eq!(refused(&fourth), Some((4, 2)));
    assert!(verified.is_none());
    assert!(!phone::accepted(&fourth, 4));
}

#[test]
fn a_phone_that_signs_with_another_key_than_the_one_it_paired_with_is_refused() {
    let impostor = Identity::new(own_phone().id(), counting(0x70));
    let mut accessory = Verifying::new(knowing(&[&own_phone()]));
    let phone = phone::Verify::new(impostor, key(ACCESSORY_KEY), counting(0xA0));

    assert!(verified_with(&phone, &mut accessory).is_none());
}

#[test]
fn the_phone_refuses_an_accessory_that_signs_with_another_key_than_the_one_it_paired_with() {
    let mut accessory = Verifying::new(knowing(&[&own_phone()]));
    accessory.identity = Identity::new(ACCESSORY_ID, counting(0x21));
    let phone = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA0));

    let second = accessory.says(&phone.first());

    assert!(phone::accepted(&second, 2));
    assert!(phone.third(&second).is_none());
}

#[test]
fn the_phone_is_looked_up_among_those_known_when_the_third_step_arrives() {
    let mut accessory = Verifying::new(Phones::new());
    let phone = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA0));
    let second = accessory.says(&phone.first());
    let (third, _) = phone.third(&second).expect("配件的签名有效");

    accessory.known = knowing(&[&own_phone()]);
    let (fourth, verified) = accessory.step(&third);

    assert!(phone::accepted(&fourth, 4));
    assert!(verified.is_some());
}

#[test]
fn a_third_step_altered_in_any_part_is_refused() {
    for at in [5, 60, 124] {
        let mut accessory = Verifying::new(reference_phones());
        accessory.says(&hex(VERIFY_1));
        let mut third = hex(VERIFY_3);
        third[at] ^= 0x01;

        let (fourth, verified) = accessory.step(&third);

        assert_eq!(refused(&fourth), Some((4, 2)), "第 {at} 个字节");
        assert!(verified.is_none());
    }
}

#[test]
fn a_first_verify_step_without_a_key_of_the_right_length_is_refused() {
    let mut accessory = Verifying::new(reference_phones());

    for body in [
        hex("060101"),
        hex("06010103021122"),
        [hex("0601010321").as_slice(), &[7; 33]].concat(),
    ] {
        assert_eq!(refused(&accessory.says(&body)), Some((2, 1)));
    }

    assert!(phone::accepted(&accessory.says(&hex(VERIFY_1)), 2));
}

#[test]
fn a_phone_key_that_yields_no_shared_secret_is_refused() {
    let mut accessory = Verifying::new(reference_phones());
    let all_zero = [hex("0601010320").as_slice(), &[0; 32]].concat();

    assert_eq!(accessory.says(&all_zero), hex("060102070102"));
    assert_eq!(accessory.says(&hex(VERIFY_3)), hex("060102070101"));
    assert!(phone::accepted(&accessory.says(&hex(VERIFY_1)), 2));
}

#[test]
fn a_third_verify_step_needs_a_first_step_before_it() {
    let mut accessory = Verifying::new(reference_phones());

    assert_eq!(refused(&accessory.says(&hex(VERIFY_3))), Some((2, 1)));

    accessory.says(&hex(VERIFY_1));
    assert!(accessory.step(&hex(VERIFY_3)).1.is_some());
    assert_eq!(refused(&accessory.says(&hex(VERIFY_3))), Some((2, 1)));
}

#[test]
fn a_third_verify_step_without_its_sealed_part_is_refused_and_the_handshake_starts_over() {
    let mut accessory = Verifying::new(reference_phones());
    accessory.says(&hex(VERIFY_1));

    assert_eq!(refused(&accessory.says(&hex("060103"))), Some((4, 1)));
    assert_eq!(refused(&accessory.says(&hex(VERIFY_3))), Some((2, 1)));
}

/// 无法解析的、没有步数的、步数不符的正文。
fn unreadable() -> Vec<Vec<u8>> {
    vec![
        vec![],
        hex("06"),
        hex("0602"),
        hex("0600"),
        hex("06020101"),
        hex("060109"),
        hex("060102"),
        hex("0320244fe3b963e899dd295baffce248d3530f3a9a7479ba063002680ebfe7adad49"),
    ]
}

#[test]
fn an_unreadable_verify_request_is_answered_with_the_step_that_was_due_and_ends_the_handshake() {
    for body in unreadable() {
        let mut accessory = Verifying::new(reference_phones());
        assert_eq!(refused(&accessory.says(&body)), Some((2, 1)), "{body:02x?}");

        accessory.says(&hex(VERIFY_1));
        assert_eq!(refused(&accessory.says(&body)), Some((4, 1)), "{body:02x?}");
        assert_eq!(refused(&accessory.says(&hex(VERIFY_3))), Some((2, 1)));
    }
}

#[test]
fn a_first_verify_step_starts_over_whenever_it_comes() {
    let mut accessory = Verifying::new(reference_phones());

    // 进行到中途。
    accessory.says(&hex(VERIFY_1));
    assert!(phone::accepted(&accessory.says(&hex(VERIFY_1)), 2));
    assert!(accessory.step(&hex(VERIFY_3)).1.is_some());

    // 完成之后。
    assert!(phone::accepted(&accessory.says(&hex(VERIFY_1)), 2));

    // 未能完成之后。
    assert_eq!(
        refused(&accessory.says(&hex(VERIFY_3_KEYS_SWAPPED))),
        Some((4, 2))
    );
    assert!(phone::accepted(&accessory.says(&hex(VERIFY_1)), 2));
    assert!(accessory.step(&hex(VERIFY_3)).1.is_some());
}

#[test]
fn starting_over_forgets_the_keys_of_the_earlier_run() {
    let mut accessory = Verifying::new(reference_phones());
    accessory.says(&hex(VERIFY_1));

    accessory.fresh = counting(0x02);
    accessory.says(&hex(VERIFY_1));

    assert_eq!(refused(&accessory.says(&hex(VERIFY_3))), Some((4, 2)));
}

#[test]
fn a_verify_request_while_a_computation_is_out_is_refused_and_the_computation_still_lands() {
    let mut accessory = Verifying::new(reference_phones());

    let responding = work(accessory.request(&hex(VERIFY_1)));
    assert_eq!(
        refused(&reply(accessory.request(&hex(VERIFY_1)))),
        Some((2, 1))
    );
    let (second, _) = accessory
        .verify
        .worked(responding.run())
        .expect("正在等待该结果");
    assert!(phone::accepted(&second, 2));

    let checking = work(accessory.request(&hex(VERIFY_3)));
    assert_eq!(
        refused(&reply(accessory.request(&hex(VERIFY_1)))),
        Some((4, 1))
    );
    let (fourth, verified) = accessory
        .verify
        .worked(checking.run())
        .expect("正在等待该结果");
    assert_eq!(fourth, hex("060104"));
    assert!(verified.is_some());
}

#[test]
fn a_result_the_verification_is_not_waiting_for_is_dropped() {
    let identity = accessory();
    let mut accessory = Verifying::new(reference_phones());
    let respond = || {
        work(Verify::new().request(&hex(VERIFY_1), &identity, &Phones::new(), counting(0x01))).run()
    };

    assert!(accessory.verify.worked(respond()).is_none());

    let responding = work(accessory.request(&hex(VERIFY_1)));
    assert!(accessory.verify.worked(Worked::Check(None)).is_none());
    assert!(accessory.verify.worked(responding.run()).is_some());
    assert!(accessory.verify.worked(respond()).is_none());

    let checking = work(accessory.request(&hex(VERIFY_3)));
    assert!(accessory.verify.worked(respond()).is_none());
    assert!(accessory.verify.worked(checking.run()).is_some());
}

// 对照值：配对的第 5、6 步。会话密钥是自 0x80 起的 64 个字节。
const SETUP_KEY: &str = "666aa04f63605ff97c1bb8dd00b03fdfb123a1fa614dfddffebd9fb348f572e1";
const SETUP_5_SEALED: &str = "\
    09fe55949936550e8c28391c5308ecebbeec797e4b9f695ced50c51c88a348e03a925236beb084570e2d440f\
    8341f009df137001df10c9701656565a246850bf108c22107164d32df8376ea16b2b11a049f855c4edfb6ae9\
    403bb651e6e9c8103acccbbcafe6faf0cd165e054d7fd8bcce498e5cb2da2cdd7c81183b538cfddb6bf1bd7b\
    62a9c260ae4d643ef2ec168d59d4d0bb6e46ebbf7009";
const SETUP_5_BAD_SIGNATURE: &str = "\
    09fe55949936550e8c28391c5308ecebbeec797e4b9f695ced50c51c88a348e03a925236beb084570e2d440f\
    8341f009df137001df10c9701656565a246850bf108c22107164d32df8376ea16b2b11a049f855c4edfb6ae9\
    403bb651e6e9c8103acccbbcafe6faf0cd165e054d7fd8bcce498e5cb2da2cdd7c81183b538cfddb6bf1bd7b\
    62a9c260ae4cfa4bba873c93d5c28ea1a4b0d7988571";
const SETUP_6_PLAIN_BEFORE_SIGNATURE: &str = "\
    012434443042394336452d334137462d344532312d394235442d364332413146304538443333032029acbae1\
    41bccaf0b22e1a94d34d0bc7361e526d0bfe12c89794bc9322966dd70a40";
const SETUP_6_SIGNED: &str = "\
    6004b1fae15e67baee3aac0b3f9cab900385ac260c18e21bf82be8871f459d4d34443042394336452d334137\
    462d344532312d394235442d36433241314630453844333329acbae141bccaf0b22e1a94d34d0bc7361e526d\
    0bfe12c89794bc9322966dd7";

fn session(key: [u8; 64]) -> Session {
    Session {
        key,
        phone_proof: [0; 64],
        accessory_proof: [0; 64],
    }
}

fn exchange(key: [u8; 64], sealed: &str) -> Option<(Vec<u8>, Paired)> {
    let done = Work::Exchange {
        session: session(key),
        sealed: hex(sealed),
        identity: accessory(),
    }
    .run();
    match done {
        Worked::Exchange(exchanged) => {
            exchanged.map(|exchanged| (exchanged.sealed, exchanged.phone))
        }
        _ => panic!("不是本次计算的结果"),
    }
}

#[test]
fn the_sixth_setup_step_is_laid_out_the_way_another_implementation_expects() {
    let (sealed, phone) = exchange(counting(0x80), SETUP_5_SEALED).expect("签名有效");

    assert_eq!(
        phone,
        Paired {
            id: PHONE_ID.to_vec(),
            key: key(PHONE_KEY)
        }
    );
    let plain = open(&hex(SETUP_KEY), b"PS-Msg06", &sealed);
    let before_signature = hex(SETUP_6_PLAIN_BEFORE_SIGNATURE);
    assert_eq!(plain.len(), before_signature.len() + 64);
    assert_eq!(plain[..before_signature.len()], before_signature);
    assert!(signed(
        ACCESSORY_KEY,
        &hex(SETUP_6_SIGNED),
        &plain[before_signature.len()..]
    ));
}

#[test]
fn a_fifth_setup_step_with_a_broken_signature_is_refused() {
    assert!(exchange(counting(0x80), SETUP_5_BAD_SIGNATURE).is_none());
}

#[test]
fn the_fifth_setup_step_only_opens_under_the_session_key_it_was_built_for() {
    let mut other = counting(0x80);
    other[0] ^= 0x01;

    assert!(exchange(other, SETUP_5_SEALED).is_none());
}

/// 配件一侧的配对，交出的计算立即执行。
struct Pairing {
    setup: Setup,
    identity: Identity,
    pin: &'static str,
    /// 下一条请求所用的盐与随机数各自从哪个字节开始计数。
    fresh: u8,
}

impl Pairing {
    fn new() -> Self {
        Pairing {
            setup: Setup::new(),
            identity: accessory(),
            pin: PIN,
            fresh: 0xD0,
        }
    }

    fn request(&mut self, body: &[u8]) -> Step {
        let fresh = Fresh {
            salt: counting(self.fresh),
            secret: counting(self.fresh.wrapping_add(0x10)),
        };
        self.setup.request(body, self.pin, &self.identity, fresh)
    }

    fn step(&mut self, body: &[u8]) -> (Vec<u8>, Option<Paired>) {
        match self.request(body) {
            Step::Reply(reply) => (reply, None),
            Step::Work(work) => self.setup.worked(work.run()).expect("正在等待该结果"),
        }
    }

    fn says(&mut self, body: &[u8]) -> Vec<u8> {
        self.step(body).0
    }
}

fn pairing_phone() -> phone::Setup {
    phone::Setup::new(Identity::new(PHONE_ID, counting(0x60)), PIN, counting(0x30))
}

/// 手机与配件完成前四步，给出第 5 步的正文。
fn agreed(phone: &mut phone::Setup, accessory: &mut Pairing) -> Vec<u8> {
    let second = accessory.says(&phone.first());
    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    let fourth = accessory.says(&third);
    phone.fifth(&fourth).expect("口令相同")
}

#[test]
fn the_six_setup_steps_are_framed_the_way_another_implementation_expects() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let challenge = Challenge::new(PIN, counting(0xD0), counting(0xE0));

    let first = phone.first();
    assert_eq!(first, hex("060101000100"));

    let second = accessory.says(&first);
    let public = challenge.public();
    let mut expected = hex("06010203ff");
    expected.extend(&public[..255]);
    expected.extend(hex("0381"));
    expected.extend(&public[255..]);
    expected.extend(hex("0210"));
    expected.extend(challenge.salt());
    assert_eq!(second, expected);

    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    assert_eq!(third[..5], hex("06010303ff"));

    let fourth = accessory.says(&third);
    assert_eq!(fourth[..5], hex("0601040440"));
    assert_eq!(fourth.len(), 5 + 64);

    let fifth = phone.fifth(&fourth).expect("口令相同");
    assert_eq!(fifth[..5], hex("060105059a"));

    let (sixth, paired) = accessory.step(&fifth);
    assert_eq!(sixth[..5], hex("060106059a"));
    assert_eq!(sixth.len(), 5 + 0x9a);
    assert_eq!(
        paired,
        Some(Paired {
            id: PHONE_ID.to_vec(),
            key: Identity::new(PHONE_ID, counting(0x60)).public(),
        })
    );
    assert_eq!(
        phone.sixth(&sixth),
        Some(Paired {
            id: ACCESSORY_ID.to_vec(),
            key: key(ACCESSORY_KEY),
        })
    );
}

#[test]
fn a_phone_that_has_just_paired_passes_verification() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let fifth = agreed(&mut phone, &mut accessory);
    let (sixth, paired) = accessory.step(&fifth);
    let (paired, accessory_side) = (
        paired.expect("配对完成"),
        phone.sixth(&sixth).expect("配对完成"),
    );

    let mut known = Phones::new();
    known.remember(&paired.id, paired.key);
    let verifying = phone::Verify::new(
        Identity::new(PHONE_ID, counting(0x60)),
        accessory_side.key,
        counting(0xA0),
    );

    assert!(verified_with(&verifying, &mut Verifying::new(known)).is_some());
}

#[test]
fn a_phone_with_another_pin_is_refused_at_the_fourth_step() {
    let mut accessory = Pairing::new();
    let mut phone = phone::Setup::new(own_phone(), "3938", counting(0x30));
    let second = accessory.says(&phone.first());
    let third = phone.third(&second).expect("第 2 步的应答可以解析");

    let fourth = accessory.says(&third);

    assert_eq!(refused(&fourth), Some((4, 2)));
    assert!(phone.fifth(&fourth).is_none());
    assert_eq!(refused(&accessory.says(&third)), Some((2, 1)));
}

#[test]
fn the_phone_refuses_an_accessory_whose_proof_shows_another_pin() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let second = accessory.says(&phone.first());
    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    let mut fourth = accessory.says(&third);
    assert!(phone.fifth(&fourth).is_some());

    fourth[10] ^= 0x01;

    assert!(phone.fifth(&fourth).is_none());
}

#[test]
fn a_fifth_setup_step_altered_or_built_under_another_identity_s_signature_is_refused() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let mut fifth = agreed(&mut phone, &mut accessory);
    fifth[40] ^= 0x01;

    let (sixth, paired) = accessory.step(&fifth);

    assert_eq!(refused(&sixth), Some((6, 2)));
    assert!(paired.is_none());
    assert!(phone.sixth(&sixth).is_none());
}

#[test]
fn a_phone_whose_identifier_does_not_fit_one_item_is_refused() {
    for (length, fits) in [(MAX_ID, true), (MAX_ID + 1, false)] {
        let mut accessory = Pairing::new();
        let id = vec![b'i'; length];
        let mut phone = phone::Setup::new(Identity::new(&id, counting(0x60)), PIN, counting(0x30));
        let fifth = agreed(&mut phone, &mut accessory);

        let (sixth, paired) = accessory.step(&fifth);

        assert_eq!(paired.map(|paired| paired.id), fits.then_some(id));
        assert_eq!(phone::accepted(&sixth, 6), fits);
        assert_eq!(refused(&sixth), (!fits).then_some((6, 2)));
    }
}

#[test]
fn setup_steps_missing_a_part_are_refused_with_the_step_that_was_due() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let second = accessory.says(&phone.first());
    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    let third = tlv8::parse(&third).expect("完整");
    let (public, proof) = (
        third.first(0x03).expect("公钥"),
        third.first(0x04).expect("证明"),
    );

    let without_proof = tlv8::serialize(&[(0x06, &[3]), (0x03, &public)]);
    assert_eq!(refused(&accessory.says(&without_proof)), Some((4, 1)));

    accessory.says(&phone.first());
    let without_key = tlv8::serialize(&[(0x06, &[3]), (0x04, &proof)]);
    assert_eq!(refused(&accessory.says(&without_key)), Some((4, 1)));

    let mut phone = pairing_phone();
    agreed(&mut phone, &mut accessory);
    assert_eq!(refused(&accessory.says(&hex("060105"))), Some((6, 1)));
    assert_eq!(refused(&accessory.says(&hex("060105"))), Some((2, 1)));
}

#[test]
fn an_unreadable_setup_request_is_answered_with_the_step_that_was_due_and_ends_the_pairing() {
    for body in unreadable() {
        let mut accessory = Pairing::new();
        assert_eq!(refused(&accessory.says(&body)), Some((2, 1)), "{body:02x?}");

        let mut phone = pairing_phone();
        let second = accessory.says(&phone.first());
        let third = phone.third(&second).expect("第 2 步的应答可以解析");
        assert_eq!(refused(&accessory.says(&body)), Some((4, 1)), "{body:02x?}");
        assert_eq!(refused(&accessory.says(&third)), Some((2, 1)));

        let mut phone = pairing_phone();
        let fifth = agreed(&mut phone, &mut accessory);
        assert_eq!(refused(&accessory.says(&body)), Some((6, 1)), "{body:02x?}");
        assert_eq!(refused(&accessory.says(&fifth)), Some((2, 1)));
    }
}

#[test]
fn setup_steps_out_of_order_are_refused() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let second = accessory.says(&phone.first());
    let third = phone.third(&second).expect("第 2 步的应答可以解析");

    // 第 5 步提前到达。
    assert_eq!(refused(&accessory.says(&hex("0601050501ff"))), Some((4, 1)));

    // 没有第 1 步的第 3 步。
    assert_eq!(refused(&accessory.says(&third)), Some((2, 1)));

    // 第 4 步之后再次收到第 3 步。
    let mut phone = pairing_phone();
    let second = accessory.says(&phone.first());
    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    assert!(phone::accepted(&accessory.says(&third), 4));
    assert_eq!(refused(&accessory.says(&third)), Some((6, 1)));
}

#[test]
fn a_first_setup_step_starts_over_whenever_it_comes() {
    let mut accessory = Pairing::new();
    let salt_of = |second: &[u8]| tlv8::parse(second).expect("完整").first(0x02);

    // 进行到中途：第 2 步之后、第 4 步之后。
    let mut phone = pairing_phone();
    let second = accessory.says(&phone.first());
    assert_eq!(salt_of(&second), Some(counting::<16>(0xD0).to_vec()));
    accessory.fresh = 0x40;
    let again = accessory.says(&phone.first());
    assert_eq!(salt_of(&again), Some(counting::<16>(0x40).to_vec()));
    let stale = phone.third(&second).expect("第 2 步的应答可以解析");
    assert_eq!(refused(&accessory.says(&stale)), Some((4, 2)));

    let mut phone = pairing_phone();
    agreed(&mut phone, &mut accessory);
    assert!(phone::accepted(&accessory.says(&phone.first()), 2));

    // 完成之后。
    let mut phone = pairing_phone();
    let fifth = agreed(&mut phone, &mut accessory);
    assert!(accessory.step(&fifth).1.is_some());
    assert_eq!(refused(&accessory.says(&fifth)), Some((2, 1)));
    let mut phone = pairing_phone();
    let fifth = agreed(&mut phone, &mut accessory);
    assert!(accessory.step(&fifth).1.is_some());
}

#[test]
fn a_setup_request_while_a_computation_is_out_is_refused_and_the_computation_still_lands() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let first = phone.first();

    let challenging = work(accessory.request(&first));
    assert_eq!(refused(&reply(accessory.request(&first))), Some((2, 1)));
    let (second, _) = accessory
        .setup
        .worked(challenging.run())
        .expect("正在等待该结果");

    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    let answering = work(accessory.request(&third));
    assert_eq!(refused(&reply(accessory.request(&first))), Some((4, 1)));
    let (fourth, _) = accessory
        .setup
        .worked(answering.run())
        .expect("正在等待该结果");

    let fifth = phone.fifth(&fourth).expect("口令相同");
    let exchanging = work(accessory.request(&fifth));
    assert_eq!(refused(&reply(accessory.request(&first))), Some((6, 1)));
    let (sixth, paired) = accessory
        .setup
        .worked(exchanging.run())
        .expect("正在等待该结果");

    assert!(paired.is_some());
    assert!(phone.sixth(&sixth).is_some());
}

#[test]
fn a_result_the_pairing_is_not_waiting_for_is_dropped() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let first = phone.first();
    let challenge = || Worked::Challenge(Box::new(Challenge::new(PIN, [0; 16], [1; 32])));

    assert!(accessory.setup.worked(challenge()).is_none());

    let challenging = work(accessory.request(&first));
    assert!(accessory.setup.worked(Worked::Exchange(None)).is_none());
    let (second, _) = accessory
        .setup
        .worked(challenging.run())
        .expect("正在等待该结果");
    assert!(accessory.setup.worked(challenge()).is_none());

    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    let answering = work(accessory.request(&third));
    assert!(accessory.setup.worked(challenge()).is_none());
    let (fourth, _) = accessory
        .setup
        .worked(answering.run())
        .expect("正在等待该结果");

    let fifth = phone.fifth(&fourth).expect("口令相同");
    let exchanging = work(accessory.request(&fifth));
    assert!(accessory.setup.worked(challenge()).is_none());
    assert!(accessory.setup.worked(exchanging.run()).is_some());
}

#[test]
fn the_phone_reads_only_the_step_it_is_due() {
    let mut accessory = Pairing::new();
    let mut phone = pairing_phone();
    let second = accessory.says(&phone.first());
    assert!(phone.fifth(&second).is_none());
    assert!(phone.sixth(&second).is_none());

    let third = phone.third(&second).expect("第 2 步的应答可以解析");
    let fourth = accessory.says(&third);
    assert!(phone.third(&fourth).is_none());
    assert!(phone.sixth(&fourth).is_none());

    let fifth = phone.fifth(&fourth).expect("口令相同");
    let sixth = accessory.says(&fifth);
    assert!(phone.third(&sixth).is_none());
    assert!(phone.fifth(&sixth).is_none());
    assert!(pairing_phone().sixth(&sixth).is_none());

    let verifying = phone::Verify::new(own_phone(), key(ACCESSORY_KEY), counting(0xA0));
    assert!(verifying.third(&sixth).is_none());
}

#[test]
fn a_reply_counts_as_accepted_only_with_the_right_step_and_no_reason() {
    assert!(phone::accepted(&hex("060104"), 4));
    assert!(!phone::accepted(&hex("060104"), 2));
    assert!(!phone::accepted(&hex("060104070102"), 4));
    assert!(!phone::accepted(&hex("0601"), 4));
    assert!(!phone::accepted(&[], 4));
}

#[test]
fn known_phones_are_kept_in_the_order_they_last_came() {
    let mut known = Phones::new();
    assert_eq!(known.key(b"one"), None);

    known.remember(b"one", [1; 32]);
    known.remember(b"two", [2; 32]);
    known.remember(b"three", [3; 32]);
    assert_eq!(known.key(b"two"), Some([2; 32]));
    let order =
        |known: &Phones| -> Vec<Vec<u8>> { known.iter().map(|(id, _)| id.to_vec()).collect() };
    assert_eq!(
        order(&known),
        [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
    );

    known.seen(b"one");
    assert_eq!(
        order(&known),
        [b"two".to_vec(), b"three".to_vec(), b"one".to_vec()]
    );
    assert_eq!(known.key(b"one"), Some([1; 32]));

    known.seen(b"nobody");
    assert_eq!(known.iter().count(), 3);

    known.remember(b"two", [9; 32]);
    assert_eq!(
        order(&known),
        [b"three".to_vec(), b"one".to_vec(), b"two".to_vec()]
    );
    assert_eq!(known.key(b"two"), Some([9; 32]));
    assert_eq!(known.iter().last(), Some((b"two".as_slice(), &[9; 32])));
}

#[test]
fn when_the_list_is_full_the_phone_that_came_longest_ago_makes_room() {
    let mut known = Phones::new();
    for number in 0..MAX_PHONES as u8 {
        known.remember(&[number], [number; 32]);
    }
    assert_eq!(known.iter().count(), MAX_PHONES);

    known.seen(&[0]);
    known.remember(b"new", [0xEE; 32]);

    assert_eq!(known.iter().count(), MAX_PHONES);
    assert_eq!(known.key(&[1]), None);
    assert_eq!(known.key(&[0]), Some([0; 32]));
    assert_eq!(known.key(&[2]), Some([2; 32]));
    assert_eq!(known.key(b"new"), Some([0xEE; 32]));

    known.remember(&[2], [0x22; 32]);
    assert_eq!(known.iter().count(), MAX_PHONES);
    assert_eq!(known.key(&[3]), Some([3; 32]));
}
