//! 输入设备：描述符与报告的字节与另行计算的值逐字节对照。
//!
//! 对照值不是由此处的实现生成的，与 CastLink 的用例出自同一批。

mod support;

use box_model::input::{Key, Turn};
use proto_carplay::hid::{click, touch_report, turned, Click, Contact, Device, CONTACTS};
use support::hex;

fn at(x: u16, y: u16, down: bool) -> Option<Contact> {
    Some(Contact { x, y, down })
}

#[test]
fn the_devices_are_told_apart_by_fixed_identifiers() {
    assert_eq!(
        Device::ALL.map(Device::uuid),
        ["2a2a2a2a", "2a2a2a2b", "2a2a2a2c", "2a2a2a2d"]
    );
    assert_eq!(
        Device::ALL,
        [
            Device::Touch,
            Device::Knob,
            Device::Media,
            Device::Telephony
        ]
    );
}

#[test]
fn the_touch_descriptor_takes_its_coordinate_limits_from_the_picture() {
    assert_eq!(CONTACTS, 2);
    assert_eq!(
        Device::Touch.descriptor(1920, 1080),
        hex("050d0904a101\
             050d0922a10209381500250175089501810215002501093375019501810295078103\
             0501268007093075109501810226380409318102c0\
             050d0922a10209381500250175089501810215002501093375019501810295078103\
             0501268007093075109501810226380409318102c0\
             c0")
    );
    assert_eq!(
        Device::Touch.descriptor(2016, 756),
        hex("050d0904a101\
             050d0922a10209381500250175089501810215002501093375019501810295078103\
             050126e007093075109501810226f40209318102c0\
             050d0922a10209381500250175089501810215002501093375019501810295078103\
             050126e007093075109501810226f40209318102c0\
             c0")
    );
}

#[test]
fn the_other_descriptors_are_the_same_for_every_picture() {
    let knob = hex(
        "05010908a1010509090115002501750195018102050c0a23020a24029502810295058101\
         05010901a100093009311581257f750895028102c009381581257f750895018106c0",
    );
    let media =
        hex("050c0901a10115002506050c0a00000ab0000ab1000acd000ab5000ab6000a9e02750895018100c0");
    let telephony = hex("050b0907a10115002511050b0900092009210926092f\
         09b009b109b209b309b409b509b609b709b809b909ba09bb0507092a750895018100c0");

    for (width, height) in [(1920, 1080), (800, 480)] {
        assert_eq!(Device::Knob.descriptor(width, height), knob);
        assert_eq!(Device::Media.descriptor(width, height), media);
        assert_eq!(Device::Telephony.descriptor(width, height), telephony);
    }
}

#[test]
fn a_touch_report_gives_every_contact_its_index_state_and_position() {
    assert_eq!(
        touch_report(&[at(960, 540, true), None]).to_vec(),
        hex("0001c0031c02010000000000")
    );
    assert_eq!(
        touch_report(&[at(600, 500, true), at(1300, 500, true)]).to_vec(),
        hex("00015802f40101011405f401")
    );
    assert_eq!(
        touch_report(&[at(600, 500, false), at(1300, 500, true)]).to_vec(),
        hex("00005802f40101011405f401")
    );
    assert_eq!(
        touch_report(&[None, at(1300, 500, true)]).to_vec(),
        hex("00000000000001011405f401")
    );
    assert_eq!(
        touch_report(&[None, None]).to_vec(),
        hex("000000000000010000000000")
    );
}

#[test]
fn a_key_is_reported_as_pressed_and_then_at_rest_on_its_device() {
    let knob = |pressed: &'static [u8]| {
        Some(Click {
            device: Device::Knob,
            pressed,
            released: &[0, 0, 0, 0],
        })
    };
    let media = |pressed: &'static [u8]| {
        Some(Click {
            device: Device::Media,
            pressed,
            released: &[0],
        })
    };

    assert_eq!(click(Key::Select), knob(&[1, 0, 0, 0]));
    assert_eq!(click(Key::Home), knob(&[2, 0, 0, 0]));
    assert_eq!(click(Key::Back), knob(&[4, 0, 0, 0]));
    assert_eq!(click(Key::Play), media(&[1]));
    assert_eq!(click(Key::Pause), media(&[2]));
    assert_eq!(click(Key::Stop), media(&[2]));
    assert_eq!(click(Key::PlayPause), media(&[3]));
    assert_eq!(click(Key::Next), media(&[4]));
    assert_eq!(click(Key::Previous), media(&[5]));
}

#[test]
fn keys_these_devices_do_not_have_are_not_reported() {
    for key in [
        Key::Menu,
        Key::Up,
        Key::Down,
        Key::Left,
        Key::Right,
        Key::VolumeUp,
        Key::VolumeDown,
        Key::Mute,
        Key::Rewind,
        Key::FastForward,
        Key::Voice,
    ] {
        assert_eq!(click(key), None, "{key:?}");
    }
}

#[test]
fn a_turn_of_the_knob_is_one_step_of_the_wheel_and_then_rest() {
    assert_eq!(
        turned(Turn::Clockwise),
        Click {
            device: Device::Knob,
            pressed: &[0, 0, 0, 0x01],
            released: &[0, 0, 0, 0],
        }
    );
    assert_eq!(
        turned(Turn::CounterClockwise),
        Click {
            device: Device::Knob,
            pressed: &[0, 0, 0, 0xFF],
            released: &[0, 0, 0, 0],
        }
    );
}
