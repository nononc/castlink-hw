use core::fmt;

/// 分帧时发现的格式错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// 数据中没有起始码。
    MissingStartCode,
    /// NAL 单元没有内容。
    EmptyUnit,
    /// NAL 单元超过 [`MAX_UNIT`](crate::MAX_UNIT)。
    UnitTooLarge,
    /// 数据在某个字段中途结束，或长度字段指向数据之外。
    Truncated,
    /// 配置记录的版本不受支持。
    UnsupportedConfig,
    /// 已记录的参数集超过 [`MOST_BYTES`](crate::sets::MOST_BYTES)。
    SetsTooLarge,
    /// 参数集的个数或长度超出配置记录所能表示的范围。
    Unrepresentable,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Error::MissingStartCode => "数据中没有起始码",
            Error::EmptyUnit => "NAL 单元没有内容",
            Error::UnitTooLarge => "NAL 单元超过长度上限",
            Error::Truncated => "数据不完整",
            Error::UnsupportedConfig => "配置记录的版本不受支持",
            Error::SetsTooLarge => "已记录的参数集超过长度上限",
            Error::Unrepresentable => "参数集的个数或长度超出配置记录所能表示的范围",
        })
    }
}

impl core::error::Error for Error {}
