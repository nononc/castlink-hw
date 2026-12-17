//! 各种错误给出的说明。

use video_framing::Error;

#[test]
fn each_error_says_what_is_wrong_with_the_data() {
    let said: Vec<String> = [
        Error::MissingStartCode,
        Error::EmptyUnit,
        Error::UnitTooLarge,
        Error::Truncated,
        Error::UnsupportedConfig,
        Error::SetsTooLarge,
        Error::Unrepresentable,
    ]
    .iter()
    .map(Error::to_string)
    .collect();

    assert_eq!(
        said,
        [
            "数据中没有起始码",
            "NAL 单元没有内容",
            "NAL 单元超过长度上限",
            "数据不完整",
            "配置记录的版本不受支持",
            "已记录的参数集超过长度上限",
            "参数集的个数或长度超出配置记录所能表示的范围",
        ]
    );
}
