//! 直接驱动虚拟车机：它按车机的方式接收，按设定的方式应答。

use std::time::Duration;

use box_types::attribute::peripheral::{Notice, Request};
use box_types::{Input, InputOf, Instant, Machine, Output, OutputOf, Strict};
use bytes::{Bytes, BytesMut};
use proto_easyconn::ble::car::{Car, Command, Event, Layout, Manner};
use proto_easyconn::ble::message::{
    status, AccessPoint, Answer, FromCar, FromPhone, Password, ACKNOWLEDGED,
};
use proto_easyconn::ble::negotiator::BIND_NOTICE;
use proto_easyconn::ble::wire::{
    encode, Coding, Event as Reassembled, Frame, Reassembler, B362, B363, B364, SERVICE,
};

type Out = OutputOf<Car>;

struct Driven {
    car: Strict<Car>,
    layout: Layout,
    now: Instant,
}

impl Driven {
    /// 车机已提供服务，手机已接入。
    fn connected(manner: Manner) -> Self {
        let layout = manner.layout;
        let mut car = Strict::new(Car::new(manner));
        let served = std::iter::from_fn(|| car.poll_output(Instant::ORIGIN)).collect::<Vec<_>>();
        assert_eq!(
            served,
            [Output::Below(Request::Serve {
                service: SERVICE,
                characteristics: layout.characteristics(),
            })]
        );
        let mut driven = Driven {
            car,
            layout,
            now: Instant::ORIGIN,
        };
        assert_eq!(
            driven.feed(Input::Below(Notice::Connected)),
            [Output::Above(Event::Connected)]
        );
        driven
    }

    fn feed(&mut self, input: InputOf<Car>) -> Vec<Out> {
        self.car.handle(self.now, input);
        std::iter::from_fn(|| self.car.poll_output(self.now)).collect()
    }

    /// 手机向用于写入的特征写入一块。
    fn written(&mut self, chunk: &[u8]) -> Vec<Out> {
        self.feed(Input::Below(Notice::Written {
            characteristic: self.layout.wiring().write(),
            value: BytesMut::from(chunk),
        }))
    }

    /// 手机写入一条报文，固定按每块 `size` 字节切分。
    fn hears(&mut self, message: &FromPhone, size: usize) -> Vec<Out> {
        let bytes = wire(&message.frame(), self.layout.wiring().coding());
        bytes
            .chunks(size)
            .flat_map(|chunk| self.written(chunk))
            .collect()
    }
}

fn wire(frame: &Frame, coding: Coding) -> Vec<u8> {
    let mut out = BytesMut::new();
    encode(frame, coding, &mut out).expect("一帧可以容纳");
    out.to_vec()
}

fn hello() -> FromPhone {
    FromPhone::ClientInfo {
        phone_type: 0,
        phone_id: "phone-1".to_string(),
    }
}

fn point(password: &str) -> AccessPoint {
    AccessPoint {
        ssid: "x".to_string(),
        password: Password(password.to_string()),
        auth: "WPA2".to_string(),
        mac: None,
        ip: Some("172.20.10.1".to_string()),
    }
}

/// 车机推送的各段拼接之后读出的报文，以及各段的长度。
fn pushed(outputs: &[Out], layout: Layout) -> (Vec<Frame>, Vec<usize>) {
    let mut reassembler = Reassembler::new();
    let mut events = Vec::new();
    let mut lengths = Vec::new();
    for output in outputs {
        if let Output::Below(Request::Notify {
            characteristic,
            value,
        }) = output
        {
            assert_eq!(*characteristic, layout.wiring().notify());
            lengths.push(value.len());
            reassembler.receive(value, &mut events);
        }
    }
    let frames = events
        .into_iter()
        .map(|event| match event {
            Reassembled::Frame(frame) => frame,
            Reassembled::Rejected(rejection) => panic!("车机推送的内容应当成帧：{rejection:?}"),
        })
        .collect();
    (frames, lengths)
}

fn heard(outputs: &[Out]) -> Vec<Event> {
    outputs
        .iter()
        .filter_map(|output| match output {
            Output::Above(event) => Some(event.clone()),
            _ => None,
        })
        .collect()
}

fn answers(outputs: &[Out], layout: Layout) -> Vec<FromCar> {
    let (frames, _) = pushed(outputs, layout);
    frames
        .into_iter()
        .map(|frame| FromCar::read(frame, layout.wiring().coding()).expect("可以解析"))
        .collect()
}

#[test]
fn each_layout_shows_its_own_characteristics() {
    let shown = |layout: Layout| {
        layout
            .characteristics()
            .iter()
            .map(|found| (found.uuid, found.notifies, found.writes))
            .collect::<Vec<_>>()
    };

    assert_eq!(shown(Layout::Single), [(B364, true, true)]);
    assert_eq!(
        shown(Layout::Split),
        [(B363, false, true), (B364, true, false)]
    );
    assert_eq!(shown(Layout::Shared), [(B362, true, true)]);
}

#[test]
fn the_introduction_is_answered_with_abilities_or_with_a_bare_acknowledgement() {
    let mut acknowledging = Driven::connected(Manner::default());
    let mut telling = Driven::connected(Manner {
        acknowledges: false,
        support_function: Some(1),
        ..Manner::default()
    });

    let acknowledged = acknowledging.hears(&hello(), 20);
    let told = telling.hears(&hello(), 20);

    assert_eq!(heard(&acknowledged), [Event::Heard(hello())]);
    let (frames, lengths) = pushed(&acknowledged, Layout::Single);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].command, ACKNOWLEDGED);
    assert!(lengths.iter().all(|length| *length <= 20));
    match answers(&told, Layout::Single).as_slice() {
        [FromCar::CarInfo(info)] => assert_eq!(info.support_function, Some(1)),
        other => panic!("应当应答能力：{other:?}"),
    }
}

#[test]
fn requests_are_answered_with_the_listed_statuses_and_the_last_one_repeats() {
    let mut driven = Driven::connected(Manner {
        layout: Layout::Shared,
        statuses: vec![
            status::AUTH_PENDING,
            status::USES_PHONE_ACCESS_POINT,
            status::SUCCEEDED,
            status::NEEDS_PHONE_TO_JOIN,
        ],
        ..Manner::default()
    });

    let kinds: Vec<_> = (0..6)
        .map(|_| {
            let outputs = driven.hears(&FromPhone::BuildNet, 20);
            match answers(&outputs, Layout::Shared).as_slice() {
                [FromCar::BuildNet(reply)] => reply.answer(),
                other => panic!("应当应答建网的结果：{other:?}"),
            }
        })
        .collect();

    let join = Answer::Join {
        ssid: "CarAP-1234".to_string(),
        password: Password("car-secret-1".to_string()),
    };
    assert_eq!(
        kinds,
        [
            Answer::Pending,
            Answer::WantsAccessPoint,
            // 热点只随「要求手机连接」的状态给出。
            Answer::AlreadyUp,
            join.clone(),
            join.clone(),
            join
        ]
    );
    // 另一部手机接入，从头开始应答。
    driven.feed(Input::Below(Notice::Disconnected));
    driven.feed(Input::Below(Notice::Connected));
    let outputs = driven.hears(&FromPhone::BuildNet, 20);
    assert!(matches!(
        answers(&outputs, Layout::Shared).as_slice(),
        [FromCar::BuildNet(reply)] if reply.answer() == Answer::Pending
    ));
}

#[test]
fn a_car_with_no_statuses_or_no_address_stays_silent() {
    let mut driven = Driven::connected(Manner {
        statuses: Vec::new(),
        address: None,
        ..Manner::default()
    });

    let requested = driven.hears(&FromPhone::BuildNet, 20);
    let handed = driven.hears(&FromPhone::AccessPoint(point("12345678")), 20);

    assert_eq!(
        requested,
        [Output::Above(Event::Heard(FromPhone::BuildNet))]
    );
    assert_eq!(
        handed,
        [Output::Above(Event::Heard(FromPhone::AccessPoint(point(
            "12345678"
        ))))]
    );
}

#[test]
fn a_chunk_that_starts_with_the_head_byte_makes_the_car_drop_what_it_had_gathered() {
    // 该密码使帧中的一个帧头字节在按每块 20 字节切分时恰好位于块首。
    let message = FromPhone::AccessPoint(point("0123456789abcdef$xyz"));
    let bytes = wire(&message.frame(), Coding::Plain);
    assert_eq!(bytes[60], b'$');
    let mut rigid = Driven::connected(Manner {
        layout: Layout::Shared,
        ..Manner::default()
    });
    let mut careful = Driven::connected(Manner {
        layout: Layout::Shared,
        ..Manner::default()
    });

    let lost = rigid.hears(&message, 20);
    let mut kept = Vec::new();
    for chunk in [&bytes[..20], &bytes[20..40], &bytes[40..59], &bytes[59..]] {
        kept.extend(careful.written(chunk));
    }

    assert!(heard(&lost).is_empty(), "{lost:?}");
    assert_eq!(heard(&kept), [Event::Heard(message)]);
}

#[test]
fn once_a_frames_length_is_gathered_the_car_takes_it_and_drops_whatever_followed() {
    let mut driven = Driven::connected(Manner {
        layout: Layout::Shared,
        ..Manner::default()
    });
    let mut two = wire(&hello().frame(), Coding::Plain);
    two.extend(wire(&FromPhone::BuildNet.frame(), Coding::Plain));

    let outputs = driven.written(&two);

    assert_eq!(heard(&outputs), [Event::Heard(hello())]);
}

#[test]
fn bytes_that_are_not_what_a_phone_writes_are_discarded_and_the_next_message_is_still_heard() {
    let mut driven = Driven::connected(Manner {
        layout: Layout::Split,
        ..Manner::default()
    });
    let from_a_car = wire(&FromCar::Acknowledged.frame(), Coding::Plain);
    let mut broken = wire(&hello().frame(), Coding::Plain);
    let last = broken.len() - 2;
    broken[last] ^= 0x5A;

    assert_eq!(
        driven.written(&from_a_car),
        [Output::Above(Event::Discarded)]
    );
    assert_eq!(driven.written(&broken), [Output::Above(Event::Discarded)]);
    assert_eq!(
        driven.written(&[b'$', 0x30, 0x01]),
        [Output::Above(Event::Discarded)]
    );
    assert!(driven.written(b"no frame here").is_empty());
    // 写入其他特征的内容不计入。
    let elsewhere = driven.feed(Input::Below(Notice::Written {
        characteristic: B364,
        value: BytesMut::from(&wire(&hello().frame(), Coding::Plain)[..]),
    }));
    assert!(elsewhere.is_empty());
    assert_eq!(heard(&driven.hears(&hello(), 7)), [Event::Heard(hello())]);
}

#[test]
fn the_unframed_notice_is_pushed_whole_once_after_the_set_delay() {
    let mut driven = Driven::connected(Manner {
        notify_chunk: 5,
        ..Manner::default()
    });
    let due = Instant::ORIGIN + Duration::from_millis(1500);

    assert_eq!(driven.car.next_wake(), Some(due));
    driven.now = due;
    let outputs = driven.feed(Input::Tick);

    assert_eq!(
        outputs,
        [Output::Below(Request::Notify {
            characteristic: B364,
            value: Bytes::from_static(BIND_NOTICE),
        })]
    );
    assert_eq!(driven.car.next_wake(), None);
    let mut silent = Driven::connected(Manner {
        binds_after: None,
        ..Manner::default()
    });
    assert_eq!(silent.car.next_wake(), None);
    let mut gone = Driven::connected(Manner::default());
    gone.feed(Input::Below(Notice::Disconnected));
    assert_eq!(gone.car.next_wake(), None);
    silent.feed(Input::Above(Command::HangUp));
}

#[test]
fn what_the_test_asks_it_to_push_goes_out_cut_to_the_chunk_size_and_hanging_up_disconnects() {
    let mut driven = Driven::connected(Manner {
        notify_chunk: 4,
        binds_after: None,
        ..Manner::default()
    });

    let pushed = driven.feed(Input::Above(Command::Push(Bytes::from_static(
        b"0123456789",
    ))));
    let hung_up = driven.feed(Input::Above(Command::HangUp));

    let pieces: Vec<_> = pushed
        .iter()
        .map(|output| match output {
            Output::Below(Request::Notify { value, .. }) => value.clone(),
            other => panic!("应当只有推送：{other:?}"),
        })
        .collect();
    assert_eq!(pieces, ["0123", "4567", "89"]);
    assert_eq!(hung_up, [Output::Below(Request::Disconnect)]);
}
