//! 口令证明：两侧计算得到的各个量与另行计算的值逐个对照，包括公钥、共享值以零字节开头的情形。
//!
//! 对照值不是由此处的实现生成的：一组出自 srptools，四组按公式另行计算，与 CastLink 的用例出自同一批。

mod support;

use box_sim::Rng;
use proto_carplay::srp::{respond, Challenge, Refused, Session, PUBLIC, SALT, SECRET};
use sha2::{Digest, Sha512};
use support::hex;

const MODULUS: &str = "\
    ffffffffffffffffc90fdaa22168c234c4c6628b80dc1cd129024e088a67cc74\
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
    08e24fa074e5ab3143db5bfce0fd108e4b82d120a93ad2caffffffffffffffff";

const PIN: &str = "3939";

fn salt() -> [u8; SALT] {
    core::array::from_fn(|at| 0x10 + at as u8)
}

fn secret(text: &str) -> [u8; SECRET] {
    hex(text).try_into().expect("32 字节")
}

fn sha512(parts: &[&[u8]]) -> Vec<u8> {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().to_vec()
}

/// 四种情形：两把公钥与共享值均不以零字节开头；手机的公钥、配件的公钥、共享值各自以零字节开头。
struct Vector {
    name: &'static str,
    phone_secret: &'static str,
    accessory_secret: &'static str,
    /// 两把公钥写成定长时的第一个字节：手机的、配件的。
    first_bytes: (u8, u8),
    key: &'static str,
    phone_proof: &'static str,
    accessory_proof: &'static str,
}

const VECTORS: [Vector; 4] = [
    Vector {
        name: "均不以零字节开头",
        phone_secret: "5609d14c60105181506d05b5b68348d5a05b04ddc196c25f8d8d98265526720a",
        accessory_secret: "4edc22ee3cd151992b842648473659a8f56f7030ba4f4ce7d9017047d6010a0a",
        first_bytes: (0xC9, 0x05),
        key: "f409b66f6832e7bfb77eb5b80c2e1e42e5815236b3d539afdfa469cb2eb59219\
              275fa2ae975adcbcf540b7ef0e1142a9af35af960bf28baf80ca08ab508e123e",
        phone_proof: "1a74d9a9d2035c82f388a976f394fd25f6e6a65411f1f852a0ddce58c68bff3a\
                      6817d7d46346fb62be677b4aa4d6b3463b1cde70e27eed3b33e5b2d0545d2fb8",
        accessory_proof: "09f6e04e1c1daed83a8de472815ab26ab66d57c4c6744b781fcc35cd46e39f26\
                          fbf10fa0510946c9272ff35d0007bba609a202b48b3f207d1b9ddebd3eeaf7a8",
    },
    Vector {
        name: "手机的公钥以零字节开头",
        phone_secret: "5609d14c60105181506d05b5b68348d5a05b04ddc196c25f8d8d98265526726f",
        accessory_secret: "4edc22ee3cd151992b842648473659a8f56f7030ba4f4ce7d9017047d6010a0a",
        first_bytes: (0x00, 0x05),
        key: "a222ebd5ba554ab458a64bf18233b341e79fd906db7c0910bfe23bddcae835ec\
              2bc300f651b8ea5edf297c1d32b21ce08180b9ddb57ccacf768c722859745448",
        phone_proof: "1d92bfbdd23e7c48dacdd61855c801e41492ae0cbfd56c9ce64cce134c82017c\
                      3363f6e6f941a18edba2fd89af6ecb44d12adcf211486aad8be5ed483aa1d2dd",
        accessory_proof: "ede4edd66441c0a9bc21e856de5a05f6f1a810bfdef5f060194ce82e050e0697\
                          4e27efd3e33fdd43a5768554e9119b58b26be43ecb16a0557c8a4aff042911d2",
    },
    Vector {
        name: "配件的公钥以零字节开头",
        phone_secret: "5609d14c60105181506d05b5b68348d5a05b04ddc196c25f8d8d98265526720a",
        accessory_secret: "4edc22ee3cd151992b842648473659a8f56f7030ba4f4ce7d9017047d6010a22",
        first_bytes: (0xC9, 0x00),
        key: "c04d9194a847ad10eb15fffa8bd2190bb2a90bbb150a941bbd63ebe8e0c5ab11\
              5ee7508050e2afd15f6af28a5c07df0b0b3f1c92a3f3cbfafedf5c16821a0de3",
        phone_proof: "b446e5bce894836d0fa02c503036c83137e43988b11f522b6ebdb58823c1c5fe\
                      1d6748a353a340f14586f52e20101788648bb25bb4b87effe520994479a534c7",
        accessory_proof: "71ddf77e97e2077edd10987b1a00fc4255b732b5273cb2454390c3943805952b\
                          da5ea7e62be64286cd6da5b7eabb8f63ac8e3ad5fb0534520cbe54ca194fbcce",
    },
    Vector {
        name: "共享值以零字节开头",
        phone_secret: "5609d14c60105181506d05b5b68348d5a05b04ddc196c25f8d8d98265526769c",
        accessory_secret: "4edc22ee3cd151992b842648473659a8f56f7030ba4f4ce7d9017047d6010a0a",
        first_bytes: (0xF2, 0x05),
        key: "6d5f758f08e74ffca9db51853c5ab8c25278e74084aa626988f68ea9014d9e69\
              301fde8d41d8c1bd88c06edb77e35fd78a961b25b8e77b254a07bc376ada7e26",
        phone_proof: "7b10e83587fcd7d4ec334b313dc67ef962eac0a70f50c8d6c9d62be74a373935\
                      8de139442a8465b920288eba9712b700eb77cd7efe84c920f87bb725b7acc68b",
        accessory_proof: "83c892b4210d00bed3ec856123b46986f90d749fe107747f841dbbc15fd93317\
                          c490bac0f787e06c6ada82f98e3917545cbb99eb5e476db3f89fbba0d88696f5",
    },
];

impl Vector {
    fn challenge(&self) -> Challenge {
        Challenge::new(PIN, salt(), secret(self.accessory_secret))
    }

    fn agrees_with(&self, session: &Session, side: &str) {
        let name = self.name;
        assert_eq!(
            session.key.to_vec(),
            hex(self.key),
            "{name}：{side}的会话密钥"
        );
        assert_eq!(
            session.phone_proof.to_vec(),
            hex(self.phone_proof),
            "{name}：{side}计算的手机的证明"
        );
        assert_eq!(
            session.accessory_proof.to_vec(),
            hex(self.accessory_proof),
            "{name}：{side}计算的配件的证明"
        );
    }
}

/// 一把公钥在前面补零到定长。
fn padded(public: &[u8]) -> Vec<u8> {
    let mut out = vec![0; PUBLIC - public.len()];
    out.extend(public);
    out
}

#[test]
fn both_sides_arrive_at_the_values_computed_elsewhere() {
    for vector in &VECTORS {
        let name = vector.name;
        let challenge = vector.challenge();
        assert_eq!(challenge.salt(), salt());
        assert_eq!(challenge.public()[0], vector.first_bytes.1, "{name}");

        let response = respond(
            PIN,
            &salt(),
            &challenge.public(),
            secret(vector.phone_secret),
        )
        .expect("配件的公钥可用");
        assert_eq!(padded(&response.public)[0], vector.first_bytes.0, "{name}");
        vector.agrees_with(&response.session, "手机");

        let session = challenge
            .answer(&response.public, &response.session.phone_proof)
            .expect("口令相同");
        vector.agrees_with(&session, "配件");
    }
}

#[test]
fn the_phone_arrives_at_the_values_of_another_implementation() {
    let accessory = hex(
        "5198b8e826dc4c39e91ca87bfd416de76e2d0660a4bfe5b4d8c38c8e3a90bd0c5065fd8e019501e692281\
         54003a499f1c812ca51bfba14b5540207ef59f0a16b3f1647e9595107bb602f7baae06bb509acd9b7ccce04\
         0ff8cd09ad22aea2bff8b2360b9ebd1b0cf3809aefaf134ba5d86ff67de72799751da6a70ea6972678d063\
         66cbccff78515312ea20e30eb674f3c78378e4884d7579d4b157e942c5d0a1e9a6d319bfb4a8c3ed95efee6\
         21ecd540c16dc081e51174779d2f6fff01fc4a85f910c6b76532009480746b792e74a2d0a7171c4963da528\
         a88668029c3f1719fcb21db11862907958ed40b7afdfa23e1bc40b5f79b2f61e22c164058e1418b4f065c9c\
         b9e3e32813918167fb71baf9274db7e074c26ad8e94cceda0cf75faaf7c7a25d684daecb72d49037ba2900d\
         f849fe898c6c0bec4711d76a88f85542c75ccf87689dc4eda00af97975f6caa423ec050665f16d46a938f3b\
         df739daca81011ad90e0c7d4a5aeb766f3f8b8b90bf3512430dfe04b282e948ad7f44cd4698",
    );

    let response = respond(
        "1234",
        &hex("beefcafe00112233"),
        &accessory,
        secret("1122334455667788990011223344556677889900112233445566778899001122"),
    )
    .expect("配件的公钥可用");

    assert_eq!(
        response.public,
        hex(
            "175d028d67e4f0361d83eb0891e298c4ceebbade70030a0d87523e1e24490f62e40f2a431550dce484759\
             c2c5bc1923154de3674f93e7c69c4bebc0b89565fb8d96133bead3a87483602a40235fb9215d865c31a8a9f14\
             22ecc1dd57094e7c1e729b8eb5645452549b901f3533f4b9f8637638c3098920c8ca7ebd92dd15f3cd379c832\
             468cf95ca4cf20e259c9d83267dd46d6b3ae1fc73dad6a67d49b0169c3f55c44e4a8555486b75ff9db059cdaa\
             1cfc49558bdcb6945a69866482f7b4c08f7b55132b0b7100c32d5f7a4a9767ee677a7a7ca1d59e45c921a2cf2\
             c40db3acd90132821d338ad1cc6355de1932718f9d533daf164fe4642d19aee3f1f5d0bfed1a6b1b5d8a6d049\
             1280cc2fe4d7ac6bc0b22eb21721a0c2c85e6cda20f45637b2d4dd86c5b0a3e2aac35bf5a58ce6a0be86c5180\
             d76589462557bd46848cac475e5bd108b3de53149f6ebd490bb72b9adc8b70bae9d7e6213bdd411ff670d2e1c\
             58fb9cb78f39f2938d6f138209753665f5ff24c329eb97d20b2b0f19b552"
        )
    );
    assert_eq!(
        response.session.key.to_vec(),
        hex(
            "1e7ab0e825bdad30aecdc47510d74a76f9512a24a677d558c1bd7afbc1b620032b43fb07bc9c02ef6870d9\
             2a79706b7807fee6f8981a5df890756cb4b37ed446"
        )
    );
    assert_eq!(
        response.session.phone_proof.to_vec(),
        hex(
            "9d9589a754a2c73d5cfc32763f57e10905a831928223d00d478ef69434dd144730bc8685572ee46a5f0fcb\
             8d94d66b8c37c5a49177338094eb0164fdc74dcb8c"
        )
    );
}

#[test]
fn the_phone_writes_its_key_without_leading_zeros_and_the_accessory_writes_all_of_its_own() {
    let zero_first = &VECTORS[1];
    let challenge = zero_first.challenge();
    let response = respond(
        PIN,
        &salt(),
        &challenge.public(),
        secret(zero_first.phone_secret),
    )
    .expect("配件的公钥可用");
    assert_eq!(response.public.len(), PUBLIC - 1);
    assert_ne!(response.public[0], 0);

    let accessory_zero_first = VECTORS[2].challenge();
    assert_eq!(accessory_zero_first.public().len(), PUBLIC);
    assert_eq!(accessory_zero_first.public()[0], 0);
}

#[test]
fn a_key_is_the_same_key_with_or_without_its_leading_zeros() {
    let phone_zero_first = &VECTORS[1];
    let challenge = phone_zero_first.challenge();
    let response = respond(
        PIN,
        &salt(),
        &challenge.public(),
        secret(phone_zero_first.phone_secret),
    )
    .expect("配件的公钥可用");
    let session = challenge
        .answer(&padded(&response.public), &response.session.phone_proof)
        .expect("同一把公钥");
    phone_zero_first.agrees_with(&session, "配件");

    let accessory_zero_first = &VECTORS[2];
    let public = accessory_zero_first.challenge().public();
    let response = respond(
        PIN,
        &salt(),
        &public[1..],
        secret(accessory_zero_first.phone_secret),
    )
    .expect("同一把公钥");
    accessory_zero_first.agrees_with(&response.session, "手机");
}

#[test]
fn a_key_longer_than_the_group_is_refused_whatever_its_value() {
    let vector = &VECTORS[0];
    let challenge = vector.challenge();
    let response = respond(
        PIN,
        &salt(),
        &challenge.public(),
        secret(vector.phone_secret),
    )
    .expect("配件的公钥可用");

    let mut long = vec![0];
    long.extend(&response.public);
    assert_eq!(long.len(), PUBLIC + 1);
    assert_eq!(
        challenge.answer(&long, &response.session.phone_proof).err(),
        Some(Refused)
    );

    let mut long = vec![0];
    long.extend(challenge.public());
    assert!(respond(PIN, &salt(), &long, secret(vector.phone_secret)).is_none());
}

/// 手机的证明，按公式由线上的量与会话密钥计算。
fn phone_proof(public: &[u8], accessory: &[u8], key: &[u8]) -> Vec<u8> {
    let mut group = sha512(&[&hex(MODULUS)]);
    for (mixed, byte) in group.iter_mut().zip(sha512(&[&[5]])) {
        *mixed ^= byte;
    }
    let zeros = public.iter().take_while(|byte| **byte == 0).count();
    sha512(&[
        &group,
        &sha512(&[b"Pair-Setup"]),
        &salt(),
        &public[zeros..],
        accessory,
        key,
    ])
}

#[test]
fn a_key_that_is_a_multiple_of_the_modulus_is_refused_even_with_the_proof_it_leads_to() {
    let vector = &VECTORS[0];
    let challenge = vector.challenge();
    let honest = respond(
        PIN,
        &salt(),
        &challenge.public(),
        secret(vector.phone_secret),
    )
    .expect("配件的公钥可用");
    assert_eq!(
        phone_proof(&honest.public, &challenge.public(), &honest.session.key),
        honest.session.phone_proof,
        "前提：用例中按公式计算的证明与实现计算的一致"
    );

    // 公钥是模数的倍数时共享值为零，会话密钥即为空串的散列：不知道口令同样能计算出证明。
    let key_of_nothing = sha512(&[]);
    for forged in [vec![], vec![0; PUBLIC], hex(MODULUS)] {
        let proof = phone_proof(&forged, &challenge.public(), &key_of_nothing);
        assert_eq!(
            challenge.answer(&forged, &proof).err(),
            Some(Refused),
            "{} 字节的公钥",
            forged.len()
        );
    }
}

#[test]
fn the_phone_refuses_an_accessory_key_that_is_a_multiple_of_the_modulus() {
    for forged in [vec![], vec![0; PUBLIC], hex(MODULUS)] {
        assert!(respond(PIN, &salt(), &forged, [7; SECRET]).is_none());
    }
}

#[test]
fn a_phone_with_another_pin_is_refused() {
    let vector = &VECTORS[0];
    let challenge = vector.challenge();
    let response = respond(
        "3938",
        &salt(),
        &challenge.public(),
        secret(vector.phone_secret),
    )
    .expect("配件的公钥可用");

    assert_eq!(
        challenge
            .answer(&response.public, &response.session.phone_proof)
            .err(),
        Some(Refused)
    );
}

#[test]
fn a_proof_that_differs_in_one_bit_or_in_length_is_refused() {
    let vector = &VECTORS[0];
    let challenge = vector.challenge();
    let response = respond(
        PIN,
        &salt(),
        &challenge.public(),
        secret(vector.phone_secret),
    )
    .expect("配件的公钥可用");
    let proof = response.session.phone_proof.to_vec();
    let refused = |proof: &[u8]| challenge.answer(&response.public, proof).err() == Some(Refused);

    for at in [0, 31, 63] {
        let mut other = proof.clone();
        other[at] ^= 0x80;
        assert!(refused(&other), "第 {at} 个字节不同");
    }
    assert!(refused(&proof[..63]));
    assert!(refused(&[proof.as_slice(), &[0]].concat()));
    assert!(refused(&[]));
    assert!(!refused(&proof));
}

#[test]
fn fresh_salts_and_secrets_lead_both_sides_to_the_same_session() {
    let mut rng = Rng::new(0x5350);
    for _ in 0..3 {
        let pin = format!("{:04}", rng.below(10_000));
        let salt: [u8; SALT] = rng.bytes(SALT).try_into().expect("16 字节");
        let challenge = Challenge::new(&pin, salt, rng.bytes(SECRET).try_into().expect("32 字节"));
        let response = respond(
            &pin,
            &challenge.salt(),
            &challenge.public(),
            rng.bytes(SECRET).try_into().expect("32 字节"),
        )
        .expect("配件的公钥可用");

        let session = challenge
            .answer(&response.public, &response.session.phone_proof)
            .expect("口令相同");
        assert_eq!(session.key, response.session.key);
        assert_eq!(session.accessory_proof, response.session.accessory_proof);
    }
}
