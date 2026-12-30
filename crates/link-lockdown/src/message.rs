//! 配对服务的消息：主机的请求，以及请求与应答中各项的名称。

use crate::plist::{self, Malformed, Value};

/// 配对服务在应答「设备提供何种服务」时给出的类型。
pub const LOCKDOWN: &str = "com.apple.mobile.lockdown";

/// 各种请求的名称。
pub const QUERY_TYPE: &str = "QueryType";
pub const GET_VALUE: &str = "GetValue";
pub const SET_VALUE: &str = "SetValue";
pub const START_SESSION: &str = "StartSession";
pub const STOP_SESSION: &str = "StopSession";
pub const PAIR: &str = "Pair";
pub const VALIDATE_PAIR: &str = "ValidatePair";
pub const START_SERVICE: &str = "StartService";

/// 请求与应答中各项的键。
pub const REQUEST: &str = "Request";
pub const KEY: &str = "Key";
pub const DOMAIN: &str = "Domain";
pub const VALUE: &str = "Value";
pub const TYPE: &str = "Type";
pub const ERROR: &str = "Error";
pub const RESULT: &str = "Result";
pub const ENABLE_SESSION_SSL: &str = "EnableSessionSSL";
pub const SESSION_ID: &str = "SessionID";

/// 主机可以读写的各个值的键。
pub const PRODUCT_VERSION: &str = "ProductVersion";
pub const DEVICE_PUBLIC_KEY: &str = "DevicePublicKey";
pub const WIFI_ADDRESS: &str = "WiFiAddress";
pub const UNTRUSTED_HOST_BUID: &str = "UntrustedHostBUID";

/// 应答中说明请求为何未被执行的各种错误。
pub const INVALID_REQUEST: &str = "InvalidRequest";
pub const INVALID_SERVICE: &str = "InvalidService";
pub const MISSING_VALUE: &str = "MissingValue";
pub const SET_PROHIBITED: &str = "SetProhibited";
pub const INVALID_HOST_ID: &str = "InvalidHostID";

/// 名称的字节数上限。
pub const MAX_NAME: usize = 128;

/// 请求的名称或值的键：由字母、数字、`.`、`_`、`-` 组成，不为空，不超过 [`MAX_NAME`] 字节。
///
/// 名称会写入应答。限于这些字符时，它在属性列表中的写法即其本身。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name<'a>(&'a str);

impl<'a> Name<'a> {
    /// `raw` 不是一个名称时返回 `None`。
    pub fn new(raw: &'a [u8]) -> Option<Self> {
        let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"._-".contains(byte);
        let fits = !raw.is_empty() && raw.len() <= MAX_NAME && raw.iter().all(plain);
        let name = core::str::from_utf8(raw).ok()?;
        fits.then_some(Name(name))
    }

    pub fn as_str(self) -> &'a str {
        self.0
    }
}

/// 主机的一个请求中，设备一侧据以应答的各项。其余各项不被查看。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request<'a> {
    /// 请求的名称。
    pub name: Name<'a>,
    /// 所读写的值的键。
    pub key: Option<Name<'a>>,
    /// 请求指明了值所属的域。
    pub domain: bool,
}

impl<'a> Request<'a> {
    /// 读取一个请求的正文。
    ///
    /// 正文不是顶层为字典的 XML 属性列表、其中没有名称、名称或键不是文字或不符合 [`Name`] 的限制时报错。
    /// 同一个键出现多次时采用最后一次。
    pub fn parse(body: &'a [u8]) -> Result<Self, Malformed> {
        let named = |value| match value {
            Value::String(raw) => Name::new(raw).ok_or(Malformed),
            _ => Err(Malformed),
        };
        let (mut name, mut key, mut domain) = (None, None, false);
        for entry in plist::entries(body)? {
            let (entry, value) = entry?;
            if entry == REQUEST.as_bytes() {
                name = Some(named(value)?);
            } else if entry == KEY.as_bytes() {
                key = Some(named(value)?);
            } else if entry == DOMAIN.as_bytes() {
                domain = true;
            }
        }
        let name = name.ok_or(Malformed)?;
        Ok(Request { name, key, domain })
    }
}
