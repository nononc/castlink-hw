//! 握手与记录：车机与手机两侧的握手完成之后密钥相符，记录原地加密、原地解密；与另一份实现对接；
//! 输入相同则结果相同；不合规则的输入使握手失败、使记录被拒绝。

mod support;

use std::io::{Read, Write};
use std::sync::Arc;

use box_budget::{measure, MeteredAllocator};
use box_sim::Rng;
use box_types::Job;
use proto_androidauto::secure::record::{Rejected, Unsealed, HEAD, MOST_OVERHEAD, TAG};
use proto_androidauto::secure::{Identity, Outcome, Suite, Unusable, Work};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::ResolvesClientCert;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::version::TLS12;
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, DistinguishedName, NamedGroup,
    ServerConfig, ServerConnection, SignatureScheme,
};
use support::{
    car_forged, car_identity, keys, opened, phone_forged, phone_identity, sealed, seed, shake, End,
};

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

/// 一帧承载的明文的上限。
const MOST: usize = 0x4000;

#[test]
fn both_sides_agree_on_keys_for_each_suite() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = keys(&[suite], &[]);
        assert_eq!((car.suite(), phone.suite()), (suite, suite));
        // 采用 AES-GCM 时，每条记录在密文之前写明 8 字节的随机数。
        let explicit = if suite == Suite::ChaCha20Poly1305 {
            0
        } else {
            8
        };
        assert_eq!(car.sealing.before(), HEAD + explicit);
        assert!(HEAD + explicit + TAG <= MOST_OVERHEAD);

        let mut rng = Rng::new(3);
        for len in [0, 1, 100, MOST - 1, MOST] {
            let plain = rng.bytes(len);
            // 车机到手机。
            let record = sealed(&mut car.sealing, &plain);
            assert_eq!(record.len(), HEAD + explicit + len + TAG);
            let after = (record.len() - HEAD) as u16;
            assert_eq!(
                record[..HEAD],
                [[23, 3, 3].as_slice(), &after.to_be_bytes()].concat()
            );
            assert_eq!(opened(&mut phone.opening, &record), Ok(plain.clone()));
            // 手机到车机。
            let record = sealed(&mut phone.sealing, &plain);
            assert_eq!(opened(&mut car.opening, &record), Ok(plain));
        }
    }
}

#[test]
fn the_same_plain_text_never_seals_to_the_same_record() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = keys(&[suite], &[]);
        let first = sealed(&mut car.sealing, b"same");
        let second = sealed(&mut car.sealing, b"same");
        assert_ne!(first, second, "{suite:?}");
        // 两个方向的密钥不同。
        let other = sealed(&mut phone.sealing, b"same");
        assert_ne!(first, other, "{suite:?}");
        assert_eq!(opened(&mut phone.opening, &first), Ok(b"same".to_vec()));
        assert_eq!(opened(&mut phone.opening, &second), Ok(b"same".to_vec()));
    }
}

#[test]
fn the_suite_is_the_first_the_car_offers_that_the_phone_accepts() {
    let agreed = |car: &[Suite], phone: &[Suite]| keys(car, phone).0.suite();
    // 不加限定时取默认次序中的第一种。
    assert_eq!(agreed(&[], &[]), Suite::ChaCha20Poly1305);
    // 以车机提出的次序为准。
    assert_eq!(
        agreed(&[Suite::Aes256Gcm, Suite::ChaCha20Poly1305], &[]),
        Suite::Aes256Gcm
    );
    assert_eq!(
        agreed(&[Suite::Aes128Gcm, Suite::Aes256Gcm], &[]),
        Suite::Aes128Gcm
    );
    // 手机只接受其中一种。
    assert_eq!(agreed(&[], &[Suite::Aes128Gcm]), Suite::Aes128Gcm);
    assert_eq!(
        agreed(
            &[Suite::ChaCha20Poly1305, Suite::Aes256Gcm],
            &[Suite::Aes256Gcm]
        ),
        Suite::Aes256Gcm
    );
    // 没有双方均可采用的一种时握手失败：手机发出一条告警，车机由此得知。
    let (car, phone, exchanged) = shake(&[Suite::ChaCha20Poly1305], &[Suite::Aes128Gcm], 1);
    assert!(matches!(phone, End::Failed(_)));
    assert!(matches!(car, End::Failed(_)));
    assert_eq!(exchanged.len(), 2);
    assert_eq!(exchanged[1][..3], [21, 3, 3], "手机的应答是一条告警");
}

#[test]
fn the_same_seeds_and_input_give_the_same_bytes() {
    let (car, phone, first) = shake(&[], &[], 1);
    let (_, _, again) = shake(&[], &[], 1);
    assert_eq!(first, again, "种子与输入相同时，握手的每一段字节应当相同");
    assert_eq!(first.len(), 4, "握手是两段往、两段来");
    assert!(first.iter().all(|bytes| !bytes.is_empty()));
    let (_, _, other) = shake(&[], &[], 50);
    assert_ne!(first[0], other[0], "种子不同时，第一段字节应当不同");
    // 车机发起握手的第一段字节中不写明对端的名称：手机不凭名称出示证书。
    let named = |bytes: &[u8]| bytes.windows(12).any(|window| window == b"android.auto");
    assert!(!first.iter().any(|bytes| named(bytes)));

    // 密钥同样相同：一次握手中车机加密的记录，另一次握手中的手机可以解开。
    let (mut car, _) = (car.keys(), phone.keys());
    let (_, mut phone) = keys(&[], &[]);
    let record = sealed(&mut car.sealing, b"replayed");
    assert_eq!(
        opened(&mut phone.opening, &record),
        Ok(b"replayed".to_vec())
    );
}

#[test]
fn the_handshake_does_not_depend_on_how_its_bytes_are_split() {
    let mut next = (1..).map(seed);
    let mut seed = || next.next().expect("种子");
    let (car, hello) = End::of(Work::begin(seed(), car_identity(), &[]).run());
    let End::Going(mut car) = car else {
        panic!("车机应当等待手机的应答");
    };
    // 车机的第一段字节分三次到达手机：未到齐时手机只是等待，不发出任何字节。
    let (first, rest) = hello.split_at(7);
    let (phone, reply) = End::of(Work::accept(seed(), phone_identity(), &[], first.to_vec()).run());
    assert!(reply.is_empty());
    let End::Going(phone) = phone else {
        panic!("手机应当等待其余的字节");
    };
    let (middle, last) = rest.split_at(rest.len() / 2);
    let (phone, reply) = End::of(Work::advance(seed(), phone, middle.to_vec()).run());
    assert!(reply.is_empty());
    let End::Going(phone) = phone else {
        panic!("手机应当等待其余的字节");
    };
    let (phone, reply) = End::of(Work::advance(seed(), phone, last.to_vec()).run());
    assert!(!reply.is_empty());
    let End::Going(mut phone) = phone else {
        panic!("手机应当等待车机的下一段字节");
    };
    // 手机的应答逐块到达车机，每块 300 字节。
    let mut flight = Vec::new();
    for chunk in reply.chunks(300) {
        assert!(flight.is_empty(), "到齐之前车机不应当发出字节");
        let (end, bytes) = End::of(Work::advance(seed(), car, chunk.to_vec()).run());
        flight = bytes;
        let End::Going(session) = end else {
            panic!("车机应当等待手机的最后一段字节");
        };
        car = session;
    }
    assert!(!flight.is_empty());
    // 车机的第二段字节一分为二。
    let (first, last) = flight.split_at(flight.len() / 3);
    let (end, reply) = End::of(Work::advance(seed(), phone, first.to_vec()).run());
    assert!(reply.is_empty());
    let End::Going(session) = end else {
        panic!("手机应当等待其余的字节");
    };
    phone = session;
    let (phone, reply) = End::of(Work::advance(seed(), phone, last.to_vec()).run());
    let mut phone = phone.keys();
    let (car, nothing) = End::of(Work::advance(seed(), car, reply).run());
    assert!(nothing.is_empty());
    let mut car = car.keys();

    let record = sealed(&mut car.sealing, b"to the phone");
    assert_eq!(
        opened(&mut phone.opening, &record),
        Ok(b"to the phone".to_vec())
    );
    let record = sealed(&mut phone.sealing, b"to the car");
    assert_eq!(
        opened(&mut car.opening, &record),
        Ok(b"to the car".to_vec())
    );
}

/// 另一份实现中不核对证书的一方：证书一概接受，握手中的签名不予核对。它的证书解析不接受第 1 版的证书。
#[derive(Debug)]
struct Lenient(Vec<SignatureScheme>);

impl ServerCertVerifier for Lenient {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _certificate: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _certificate: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.clone()
    }
}

impl ClientCertVerifier for Lenient {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _certificate: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _certificate: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.clone()
    }
}

/// 与实际出示的证书相同的 2048 位的身份：同另一份实现握手的用例采用。
fn strong(forged: &proto_androidauto::secure::forged::Forged) -> Identity {
    forged.identity().expect("身份可用")
}

/// 另一份实现中原样出示的证书。
#[derive(Debug)]
struct Shown(Arc<CertifiedKey>);

impl ResolvesServerCert for Shown {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

impl ResolvesClientCert for Shown {
    fn resolve(&self, _hints: &[&[u8]], _schemes: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// 另一份实现所用的算法，以及它出示的身份。
fn other(
    forged: &proto_androidauto::secure::forged::Forged,
    group: Option<NamedGroup>,
) -> (Arc<rustls::crypto::CryptoProvider>, Shown, Lenient) {
    let mut provider = rustls_rustcrypto::provider();
    if let Some(group) = group {
        provider.kx_groups.retain(|offered| offered.name() == group);
        assert_eq!(provider.kx_groups.len(), 1);
    }
    let provider = Arc::new(provider);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(forged.key.clone()));
    let key = provider
        .key_provider
        .load_private_key(key)
        .expect("私钥可用");
    let chain = vec![CertificateDer::from(forged.certificate.clone())];
    let schemes = provider
        .signature_verification_algorithms
        .supported_schemes();
    (
        provider,
        Shown(Arc::new(CertifiedKey::new(chain, key))),
        Lenient(schemes),
    )
}

/// 另一份实现充当手机。给出 `group` 时它只采用该种密钥交换。
fn other_phone(group: Option<NamedGroup>) -> ServerConnection {
    let (provider, shown, lenient) = other(phone_forged(), group);
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS12])
        .expect("支持 TLS 1.2")
        .with_client_cert_verifier(Arc::new(lenient))
        .with_cert_resolver(Arc::new(shown));
    ServerConnection::new(Arc::new(config)).expect("新建连接")
}

/// 另一份实现充当车机。`shows` 为假时它不出示证书；给出 `group` 时它只采用该种密钥交换。
fn other_car(shows: bool, group: Option<NamedGroup>) -> ClientConnection {
    let (provider, shown, lenient) = other(car_forged(), group);
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS12])
        .expect("支持 TLS 1.2")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(lenient));
    let config = if shows {
        config.with_client_cert_resolver(Arc::new(shown))
    } else {
        config.with_no_client_auth()
    };
    let name = ServerName::try_from("android.auto").expect("名称");
    ClientConnection::new(Arc::new(config), name).expect("新建连接")
}

/// 取出另一份实现待发出的字节。
fn drained(connection: &mut rustls::ConnectionCommon<impl Sized>) -> Vec<u8> {
    let mut bytes = Vec::new();
    while connection.wants_write() {
        connection.write_tls(&mut bytes).expect("写出");
    }
    bytes
}

/// 把字节交给另一份实现。
fn fed(
    connection: &mut rustls::ConnectionCommon<impl Sized>,
    mut bytes: &[u8],
) -> Result<(), rustls::Error> {
    while !bytes.is_empty() {
        connection.read_tls(&mut bytes).expect("读入");
        connection.process_new_packets()?;
    }
    Ok(())
}

#[test]
fn the_car_shakes_hands_with_another_implementation_and_exchanges_records() {
    // 末一例中另一份实现只有 P-256 一种密钥交换。
    let cases = Suite::ALL.map(|suite| (suite, None));
    let narrow = (Suite::Aes128Gcm, Some(NamedGroup::secp256r1));
    for (suite, group) in cases.into_iter().chain([narrow]) {
        let mut phone = other_phone(group);
        let work = Work::begin(seed(1), strong(car_forged()), &[suite]);
        let (mut car, mut bytes) = End::of(work.run());
        let mut step = 2;
        let mut car = loop {
            fed(&mut phone, &bytes).expect("另一份实现接受车机的字节");
            let reply = drained(&mut phone);
            let End::Going(session) = car else {
                panic!("车机的握手应当尚未完成");
            };
            (car, bytes) = End::of(Work::advance(seed(step), session, reply).run());
            step += 1;
            if let End::Done(keys) = car {
                break keys;
            }
        };
        assert!(bytes.is_empty() && !phone.is_handshaking());
        assert_eq!(car.suite(), suite);

        // 另一份实现加密的内容，车机可以解开；车机加密的记录，另一份实现可以解开。
        let mut rng = Rng::new(7);
        for len in [0, 1, 300, MOST] {
            let plain = rng.bytes(len);
            if len > 0 {
                phone.writer().write_all(&plain).expect("写内容");
                let record = drained(&mut phone);
                assert_eq!(
                    opened(&mut car.opening, &record),
                    Ok(plain.clone()),
                    "{suite:?}"
                );
            }
            let record = sealed(&mut car.sealing, &plain);
            fed(&mut phone, &record).expect("另一份实现可以解开");
            let mut got = vec![0; len];
            if len > 0 {
                phone.reader().read_exact(&mut got).expect("读内容");
            }
            assert_eq!(got, plain, "{suite:?}");
        }
    }
}

#[test]
fn the_phone_shakes_hands_with_another_implementation_and_exchanges_records() {
    let cases = Suite::ALL.map(|suite| (suite, None));
    let narrow = (Suite::Aes128Gcm, Some(NamedGroup::secp256r1));
    for (suite, group) in cases.into_iter().chain([narrow]) {
        let mut car = other_car(true, group);
        let hello = drained(&mut car);
        let (mut phone, mut bytes) =
            End::of(Work::accept(seed(1), strong(phone_forged()), &[suite], hello).run());
        let mut step = 2;
        let mut phone = loop {
            fed(&mut car, &bytes).expect("另一份实现接受手机的字节");
            match phone {
                End::Done(keys) => break keys,
                End::Failed(why) => panic!("握手失败：{why}"),
                End::Going(session) => {
                    let flight = drained(&mut car);
                    (phone, bytes) = End::of(Work::advance(seed(step), session, flight).run());
                    step += 1;
                }
            }
        };
        assert!(!car.is_handshaking());
        assert_eq!(phone.suite(), suite);

        let mut rng = Rng::new(9);
        for len in [1, 300, MOST] {
            let plain = rng.bytes(len);
            car.writer().write_all(&plain).expect("写内容");
            let record = drained(&mut car);
            assert_eq!(
                opened(&mut phone.opening, &record),
                Ok(plain.clone()),
                "{suite:?}"
            );
            let record = sealed(&mut phone.sealing, &plain);
            fed(&mut car, &record).expect("另一份实现可以解开");
            let mut got = vec![0; len];
            car.reader().read_exact(&mut got).expect("读内容");
            assert_eq!(got, plain, "{suite:?}");
        }
    }
}

#[test]
fn a_car_that_shows_no_certificate_is_refused() {
    let mut car = other_car(false, None);
    let hello = drained(&mut car);
    let (mut phone, mut bytes) = End::of(Work::accept(seed(1), phone_identity(), &[], hello).run());
    for step in 2..6 {
        if fed(&mut car, &bytes).is_err() {
            break;
        }
        let End::Going(session) = phone else {
            break;
        };
        let flight = drained(&mut car);
        (phone, bytes) = End::of(Work::advance(seed(step), session, flight).run());
    }
    assert!(
        matches!(phone, End::Failed(_)),
        "没有出示证书的车机不应当通过握手"
    );
}

#[test]
fn bytes_that_are_not_a_handshake_fail_it() {
    // 手机一侧：第一段字节不是握手。
    let mut rng = Rng::new(13);
    for _ in 0..20 {
        let garbage = rng.bytes(60);
        let worked = Work::accept(seed(1), phone_identity(), &[], garbage).run();
        assert!(matches!(worked.outcome, Outcome::Failed(_)));
    }
    // 车机一侧：应答不是握手；应答中有一个字节被改动。
    let begun = || match End::of(Work::begin(seed(1), car_identity(), &[]).run()) {
        (End::Going(session), hello) => (session, hello),
        _ => panic!("车机应当等待手机的应答"),
    };
    let (car, hello) = begun();
    let worked = Work::advance(seed(2), car, rng.bytes(80)).run();
    assert!(matches!(worked.outcome, Outcome::Failed(_)));

    let (_, reply) = End::of(Work::accept(seed(2), phone_identity(), &[], hello).run());
    let mut failed = 0;
    for at in (0..reply.len()).step_by(reply.len() / 40) {
        let (car, _) = begun();
        let mut torn = reply.clone();
        torn[at] ^= 0x40;
        let worked = Work::advance(seed(3), car, torn).run();
        failed += usize::from(matches!(worked.outcome, Outcome::Failed(_)));
    }
    // 改动证书中与握手无关的字节不影响握手，其余的改动使握手失败。
    assert!(failed > 20, "{failed}");
}

#[test]
fn a_peer_that_gives_up_during_the_handshake_fails_it() {
    // 致命的告警：握手失败。
    let fatal = [21, 3, 3, 0, 2, 2, 40];
    let failed = |worked: proto_androidauto::secure::Worked| match worked.outcome {
        Outcome::Failed(reason) => reason,
        _ => panic!("握手应当失败"),
    };
    // 手机一侧：车机的第一段字节之后是告警。
    let (car, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    let hello = [&hello[..], &fatal].concat();
    let worked = Work::accept(seed(2), phone_identity(), &[], hello).run();
    assert!(failed(worked).contains("HandshakeFailure"));
    // 车机一侧：手机的应答是告警。
    let End::Going(car) = car else {
        panic!("车机应当等待手机的应答");
    };
    let worked = Work::advance(seed(3), car, fatal.to_vec()).run();
    assert!(failed(worked).contains("HandshakeFailure"));
}

#[test]
fn content_that_follows_the_last_handshake_bytes_at_once_fails_it() {
    // 握手的字节与其后的内容不在同一条消息中：握手完成的一步只应当见到握手的字节。
    let (car, _, exchanged) = shake(&[], &[], 1);
    let mut car = car.keys();
    let record = sealed(&mut car.sealing, b"too early");
    let (_, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    let (phone, _) = End::of(Work::accept(seed(2), phone_identity(), &[], hello).run());
    let End::Going(phone) = phone else {
        panic!("手机应当等待车机的第二段字节");
    };
    let more = [&exchanged[2][..], &record].concat();
    let worked = Work::advance(seed(4), phone, more).run();
    assert!(matches!(worked.outcome, Outcome::Failed(_)));
}

#[test]
fn a_chain_longer_than_the_room_set_aside_is_shown_whole() {
    let chain = |forged: &proto_androidauto::secure::forged::Forged| {
        let chain = vec![forged.certificate.clone(); 8];
        Identity::new(chain, &forged.key).expect("身份可用")
    };
    let long = 8 * car_forged().certificate.len();
    assert!(long > 4096);
    let car = (chain(car_forged()), &[][..]);
    let phone = (chain(phone_forged()), &[][..]);
    let (car, phone, exchanged) = support::shake_as(car, phone, 1);
    // 手机的应答与车机的第二段字节中各有一条证书链。
    assert!(exchanged[1].len() > long && exchanged[2].len() > long);
    let (mut car, mut phone) = (car.keys(), phone.keys());
    let record = sealed(&mut car.sealing, b"whole");
    assert_eq!(opened(&mut phone.opening, &record), Ok(b"whole".to_vec()));
}

#[test]
fn bytes_left_over_when_the_handshake_finishes_fail_it() {
    let (car, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    let (phone, reply) = End::of(Work::accept(seed(2), phone_identity(), &[], hello).run());
    let (End::Going(car), End::Going(phone)) = (car, phone) else {
        panic!("双方均应当尚未完成");
    };
    let (car, flight) = End::of(Work::advance(seed(3), car, reply).run());
    let End::Going(car) = car else {
        panic!("车机应当等待手机的最后一段字节");
    };
    // 手机一侧：车机的第二段字节之后多出不成一条记录的字节。
    let more = [&flight[..], &[23, 3, 3]].concat();
    let worked = Work::advance(seed(4), phone, more).run();
    assert!(matches!(worked.outcome, Outcome::Failed(_)));
    // 车机一侧：手机的最后一段字节之后同样如此。
    let phone = Work::accept(seed(2), phone_identity(), &[], {
        let (_, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
        hello
    });
    let End::Going(phone) = End::of(phone.run()).0 else {
        panic!("手机应当等待车机的第二段字节");
    };
    let (_, last) = End::of(Work::advance(seed(4), phone, flight).run());
    let more = [&last[..], &[23, 3, 3]].concat();
    let worked = Work::advance(seed(5), car, more).run();
    assert!(matches!(worked.outcome, Outcome::Failed(_)));
}

#[test]
fn bytes_after_the_handshake_has_finished_fail_it() {
    let (car, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    let (phone, reply) = End::of(Work::accept(seed(2), phone_identity(), &[], hello).run());
    let (End::Going(car), End::Going(phone)) = (car, phone) else {
        panic!("双方均应当尚未完成");
    };
    let (_, flight) = End::of(Work::advance(seed(3), car, reply).run());
    // 车机的第二段字节之后多出一条记录。
    let mut more = flight.clone();
    more.extend([23, 3, 3, 0, 1, 0]);
    let worked = Work::advance(seed(4), phone, more).run();
    assert!(matches!(worked.outcome, Outcome::Failed(_)));
}

#[test]
fn a_record_that_was_changed_cut_or_replayed_is_rejected() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = keys(&[suite], &[]);
        let first = sealed(&mut car.sealing, b"first record");
        let second = sealed(&mut car.sealing, b"second record");

        // 次序颠倒。
        assert_eq!(opened(&mut phone.opening, &second), Err(Rejected));
        // 每一个字节被改动。
        for at in 0..first.len() {
            let mut torn = first.clone();
            torn[at] ^= 1;
            // 记录头中的版本不参与核对。
            let expected = if at == 1 || at == 2 {
                Ok(b"first record".to_vec())
            } else {
                Err(Rejected)
            };
            let mut fresh = keys(&[suite], &[]).1;
            assert_eq!(
                opened(&mut fresh.opening, &torn),
                expected,
                "{suite:?} {at}"
            );
        }
        // 被截短，或多出字节。
        for len in 0..first.len() {
            assert_eq!(opened(&mut phone.opening, &first[..len]), Err(Rejected));
        }
        let mut longer = first.clone();
        longer.push(0);
        assert_eq!(opened(&mut phone.opening, &longer), Err(Rejected));
        // 被拒绝的记录不改变序号：原样的记录此后仍然可以解开，且只能解开一次。
        assert_eq!(
            opened(&mut phone.opening, &first),
            Ok(b"first record".to_vec())
        );
        assert_eq!(opened(&mut phone.opening, &first), Err(Rejected));
        assert_eq!(
            opened(&mut phone.opening, &second),
            Ok(b"second record".to_vec())
        );
        // 另一个方向的记录。
        let own = sealed(&mut phone.sealing, b"own");
        assert_eq!(opened(&mut phone.opening, &own), Err(Rejected));
    }
}

#[test]
fn a_record_must_have_room_and_must_not_be_too_long() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = keys(&[suite], &[]);
        let before = car.sealing.before();
        for len in 0..before + TAG {
            assert_eq!(car.sealing.seal(&mut vec![0; len]), Err(Unsealed), "{len}");
        }
        // 记录头之后的长度须能以两个字节表示。
        let most = HEAD + usize::from(u16::MAX);
        assert_eq!(car.sealing.seal(&mut vec![0; most + 1]), Err(Unsealed));
        let mut record = vec![0; most];
        assert_eq!(car.sealing.seal(&mut record), Ok(()));
        let range = phone.opening.open(&mut record).expect("可以解开");
        assert_eq!(range, before..most - TAG);
        // 失败的加密不改变序号：此后的记录仍然可以解开。
        let record = sealed(&mut car.sealing, b"next");
        assert_eq!(opened(&mut phone.opening, &record), Ok(b"next".to_vec()));
    }
}

#[test]
fn sealing_and_opening_allocate_nothing() {
    for suite in Suite::ALL {
        let (mut car, mut phone) = keys(&[suite], &[]);
        let before = car.sealing.before();
        let mut record = vec![0x5A; before + MOST + TAG];
        let (opened, usage) = measure(|| {
            let mut opened = 0;
            for _ in 0..64 {
                car.sealing.seal(&mut record).expect("可以加密");
                opened += phone.opening.open(&mut record).expect("可以解开").len();
            }
            opened
        });
        assert_eq!(opened, 64 * MOST);
        assert_eq!(usage.allocations, 0, "{suite:?} {usage:?}");
    }
}

/// DER 的一个元素的内容：标签须为 `tag`。
fn content(der: &[u8], tag: u8) -> &[u8] {
    assert_eq!(der[0], tag);
    let (length, start) = match der[1] {
        short @ 0..=0x7F => (usize::from(short), 2),
        long => {
            let count = usize::from(long - 0x80);
            let length = der[2..2 + count]
                .iter()
                .fold(0, |length, digit| length << 8 | usize::from(*digit));
            (length, 2 + count)
        }
    };
    &der[start..start + length]
}

/// DER 的一个元素之后的字节。
fn after(der: &[u8]) -> &[u8] {
    let inner = content(der, der[0]);
    let start = inner.as_ptr() as usize - der.as_ptr() as usize;
    &der[start + inner.len()..]
}

/// 文本写法：每行 64 个字符的 Base64，前后各一行标明内容的种类。
fn pem(label: &str, der: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::new();
    for chunk in der.chunks(3) {
        let bits = chunk
            .iter()
            .fold(0_u32, |bits, byte| bits << 8 | u32::from(*byte))
            << (8 * (3 - chunk.len()));
        for index in 0..4 {
            if index <= chunk.len() {
                encoded.push(char::from(
                    ALPHABET[(bits >> (18 - 6 * index)) as usize & 63],
                ));
            } else {
                encoded.push('=');
            }
        }
    }
    let lines: Vec<&str> = encoded
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).expect("文本"))
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

#[test]
fn an_identity_is_read_from_der_and_from_text() {
    let forged = car_forged();
    let identity = Identity::new(vec![forged.certificate.clone()], &forged.key).expect("可用");
    assert_eq!(identity.certificate(), &forged.certificate[..]);

    // 私钥的另一种写法：PKCS#8 之内的一段即是。
    let wrapped = content(&forged.key, 0x30);
    let inner = content(after(after(wrapped)), 0x04);
    let plain = Identity::new(vec![forged.certificate.clone()], inner).expect("可用");
    assert_eq!(plain.certificate(), &forged.certificate[..]);

    // 文本写法，两种私钥均可；证书可以有若干张，出示者自身的在前。
    let chain =
        pem("CERTIFICATE", &forged.certificate) + &pem("CERTIFICATE", &phone_forged().certificate);
    for key in [
        pem("PRIVATE KEY", &forged.key),
        pem("RSA PRIVATE KEY", inner),
    ] {
        let read = Identity::from_pem(chain.as_bytes(), key.as_bytes()).expect("可用");
        assert_eq!(read.certificate(), &forged.certificate[..]);
    }

    // 现生成的身份自身给出的文本与此处另行写出的相同，读入之后是同一张证书。
    let (certificate, key) = forged.pem();
    assert_eq!(certificate, pem("CERTIFICATE", &forged.certificate));
    assert_eq!(key, pem("PRIVATE KEY", &forged.key));
    let read = Identity::from_pem(certificate.as_bytes(), key.as_bytes()).expect("可用");
    assert_eq!(read.certificate(), &forged.certificate[..]);

    // 以文本读入的身份可以完成握手。
    let key = pem("RSA PRIVATE KEY", inner);
    let read = Identity::from_pem(chain.as_bytes(), key.as_bytes()).expect("可用");
    let (car, hello) = End::of(Work::begin(seed(1), read, &[]).run());
    let (phone, reply) = End::of(Work::accept(seed(2), phone_identity(), &[], hello).run());
    let (End::Going(car), End::Going(phone)) = (car, phone) else {
        panic!("双方均应当尚未完成");
    };
    let (car, flight) = End::of(Work::advance(seed(3), car, reply).run());
    let (phone, reply) = End::of(Work::advance(seed(4), phone, flight).run());
    assert!(matches!(phone, End::Done(_)));
    let End::Going(car) = car else {
        panic!("车机应当等待手机的最后一段字节");
    };
    assert!(matches!(
        End::of(Work::advance(seed(5), car, reply).run()).0,
        End::Done(_)
    ));
}

#[test]
fn an_identity_that_cannot_be_used_is_refused() {
    let forged = car_forged();
    let unusable =
        |chain: Vec<Vec<u8>>, key: &[u8]| Identity::new(chain, key).map(|_| ()).unwrap_err();
    assert_eq!(unusable(vec![], &forged.key), Unusable::NoCertificate);
    assert_eq!(
        unusable(vec![vec![0x30, 0x00]], &forged.key),
        Unusable::Certificate
    );
    assert_eq!(
        unusable(vec![b"certificate".to_vec()], &forged.key),
        Unusable::Certificate
    );
    assert_eq!(
        unusable(vec![forged.certificate.clone()], b"key"),
        Unusable::Key
    );
    assert_eq!(
        unusable(vec![forged.certificate.clone()], &[]),
        Unusable::Key
    );
    // 私钥被截短。
    let cut = &forged.key[..forged.key.len() - 1];
    assert_eq!(
        unusable(vec![forged.certificate.clone()], cut),
        Unusable::Key
    );

    let text = |chain: &str, key: &str| {
        Identity::from_pem(chain.as_bytes(), key.as_bytes())
            .map(|_| ())
            .unwrap_err()
    };
    let certificate = pem("CERTIFICATE", &forged.certificate);
    let key = pem("PRIVATE KEY", &forged.key);
    assert_eq!(text("", &key), Unusable::NoCertificate);
    assert_eq!(text("不是证书", &key), Unusable::NoCertificate);
    assert_eq!(text(&certificate, ""), Unusable::Text);
    assert_eq!(text(&certificate, "不是私钥"), Unusable::Text);
    // 标明为证书而内容不是证书；标明为私钥而内容不是私钥；二者对调。
    assert_eq!(
        text(&pem("CERTIFICATE", b"junk"), &key),
        Unusable::Certificate
    );
    assert_eq!(
        text(&certificate, &pem("PRIVATE KEY", b"junk")),
        Unusable::Key
    );
    assert_eq!(text(&key, &certificate), Unusable::Text);
    // 文本被截断。
    assert_eq!(
        text(&certificate[..certificate.len() / 2], &key),
        Unusable::Text
    );
}

#[test]
fn a_step_and_its_result_describe_themselves() {
    let begin = Work::begin(seed(1), car_identity(), &[]);
    assert_eq!(format!("{begin:?}"), "Work(Begin)");
    let worked = begin.run();
    assert!(
        format!("{worked:?}").ends_with("字节，Pending)"),
        "{worked:?}"
    );
    let accept = Work::accept(seed(2), phone_identity(), &[], worked.outgoing.clone());
    assert_eq!(format!("{accept:?}"), "Work(Accept)");
    let Outcome::Pending(session) = worked.outcome else {
        panic!("车机应当等待手机的应答");
    };
    let advance = Work::advance(seed(3), session, b"junk junk junk".to_vec());
    assert_eq!(format!("{advance:?}"), "Work(Advance)");
    let failed = advance.run();
    assert!(format!("{failed:?}").ends_with("Failed)"), "{failed:?}");
    let (car, _) = keys(&[], &[]);
    assert_eq!(car.suite(), Suite::ChaCha20Poly1305);
    // 握手完成的一步。
    let (_, _, exchanged) = shake(&[], &[], 1);
    let (car, hello) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
    assert_eq!(hello, exchanged[0]);
    let End::Going(car) = car else {
        panic!("车机应当等待手机的应答");
    };
    let (car, _) = End::of(Work::advance(seed(3), car, exchanged[1].clone()).run());
    let End::Going(car) = car else {
        panic!("车机应当等待手机的最后一段字节");
    };
    let done = Work::advance(seed(5), car, exchanged[3].clone()).run();
    assert_eq!(format!("{done:?}"), "Worked(0 字节，Established)");
}

#[test]
fn changed_or_shuffled_handshake_bytes_never_do_worse_than_fail() {
    // 每一段握手的字节各取一份，改动其中若干个字节、截短或接上多余的字节，分成任意的几块交给对方：
    // 握手或者失败，或者等待更多的字节，或者（改动落在与握手无关之处时）继续进行。
    let (_, _, flights) = shake(&[], &[], 1);
    let mut rng = Rng::new(19);
    let mut outcomes = [0_usize; 3];
    for round in 0..240 {
        let stage = round % 4;
        // 进行到第 `stage` 段字节之前的双方。
        let (car, _) = End::of(Work::begin(seed(1), car_identity(), &[]).run());
        let mut car = Some(car);
        let mut phone = None;
        for (index, flight) in flights.iter().enumerate().take(stage) {
            if index % 2 == 0 {
                let work = match phone.take() {
                    None => Work::accept(seed(2), phone_identity(), &[], flight.clone()),
                    Some(End::Going(session)) => Work::advance(seed(4), session, flight.clone()),
                    Some(_) => panic!("手机的握手不应当已经结束"),
                };
                phone = Some(End::of(work.run()).0);
            } else {
                let Some(End::Going(session)) = car.take() else {
                    panic!("车机的握手不应当已经结束");
                };
                car = Some(End::of(Work::advance(seed(3), session, flight.clone()).run()).0);
            }
        }
        // 第 `stage` 段字节经过改动。
        let mut torn = flights[stage].clone();
        match rng.below(4) {
            0 => {
                for _ in 0..1 + rng.below(4) {
                    let at = rng.below(torn.len() as u64) as usize;
                    torn[at] ^= 1 << rng.below(8);
                }
            }
            1 => torn.truncate(rng.below(torn.len() as u64) as usize),
            2 => {
                let more = rng.below(200) as usize;
                torn.extend(rng.bytes(more));
            }
            _ => {
                let len = rng.below(400) as usize;
                torn = rng.bytes(len);
            }
        }
        let mut chunks = Vec::new();
        let mut rest = &torn[..];
        while !rest.is_empty() {
            let len = 1 + rng.below(rest.len() as u64) as usize;
            chunks.push(rest[..len].to_vec());
            rest = &rest[len..];
        }
        let mut end = if stage % 2 == 0 {
            phone.take()
        } else {
            car.take()
        };
        for chunk in chunks {
            let work = match end.take() {
                None => Work::accept(seed(2), phone_identity(), &[], chunk),
                Some(End::Going(session)) => Work::advance(seed(9), session, chunk),
                Some(other) => {
                    end = Some(other);
                    break;
                }
            };
            end = Some(End::of(work.run()).0);
        }
        match end {
            Some(End::Failed(_)) => outcomes[0] += 1,
            Some(End::Going(_)) | None => outcomes[1] += 1,
            Some(End::Done(_)) => outcomes[2] += 1,
        }
    }
    assert!(outcomes[0] > 100, "多数改动应当使握手失败：{outcomes:?}");
    assert!(outcomes[1] > 10, "被截短的字节应当使握手等待：{outcomes:?}");
}
