//! 各种错误给出的说明。

use link_usbmux::packet::Error;

#[test]
fn each_error_of_a_packet_says_what_is_wrong_with_it() {
    let said: Vec<String> = [
        Error::Length,
        Error::TooLarge,
        Error::Magic,
        Error::Protocol(9),
        Error::TcpOptions,
    ]
    .iter()
    .map(Error::to_string)
    .collect();

    assert_eq!(
        said,
        [
            "包的长度与包头不符",
            "包超过长度上限",
            "包头中的标记不符",
            "无法识别的协议编号 9",
            "TCP 头带有选项",
        ]
    );
}
