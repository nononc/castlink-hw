//! 各个用例文件共用的内容：一台真实的主机写出的请求，以及按同样的写法生成请求的函数。
#![allow(dead_code)]

/// libimobiledevice 写出的每份属性列表的开头。
pub const PROLOG: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n";

/// libimobiledevice 的配对工具写出的「询问服务的类型」，逐字节。
pub const QUERY_TYPE: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>idevicepair</string>\n\
\t<key>Request</key>\n\t<string>QueryType</string>\n</dict>\n</plist>\n";

/// 同一工具写出的「读取系统的版本」，逐字节。
pub const GET_PRODUCT_VERSION: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>idevicepair</string>\n\
\t<key>Key</key>\n\t<string>ProductVersion</string>\n\
\t<key>Request</key>\n\t<string>GetValue</string>\n</dict>\n</plist>\n";

/// 按 libimobiledevice 的写法生成一个请求：`entries` 是顶层字典之内的各项，已写成 XML。
pub fn document(entries: &str) -> Vec<u8> {
    format!("{PROLOG}<dict>\n{entries}</dict>\n</plist>\n").into_bytes()
}

/// 一项文字。
pub fn string(key: &str, value: &str) -> String {
    format!("\t<key>{key}</key>\n\t<string>{value}</string>\n")
}

/// 名为 `name` 的请求，另带有 `more` 中的各项。
pub fn request(name: &str, more: &str) -> Vec<u8> {
    let label = string("Label", "usbmuxd");
    document(&format!("{label}{more}{}", string("Request", name)))
}

/// 配对的请求，写法与 libimobiledevice 相同；三份证书的内容是填充的字节。
pub fn pair() -> Vec<u8> {
    let certificate = "\t\t<data>\n\t\tLS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tCk1JSUN1akNDQWFLZ0F3SUJB\n\t\tLS0K\n\t\t</data>\n";
    let record = format!(
        "\t<key>PairRecord</key>\n\t<dict>\n\
         \t\t<key>DeviceCertificate</key>\n{certificate}\
         \t\t<key>HostCertificate</key>\n{certificate}\
         \t\t<key>RootCertificate</key>\n{certificate}\
         \t\t<key>SystemBUID</key>\n\t\t<string>3F2504E0-4F89-41D3-9A0C-0305E82C3301</string>\n\
         \t\t<key>HostID</key>\n\t\t<string>7B6D1C4E-2A0F-4C55-9E21-5D0A3B8F1C02</string>\n\t</dict>\n"
    );
    let rest = "\t<key>ProtocolVersion</key>\n\t<string>2</string>\n\
                \t<key>PairingOptions</key>\n\t<dict>\n\t\t<key>ExtendedPairingErrors</key>\n\t\t<true/>\n\t</dict>\n";
    let label = string("Label", "usbmuxd");
    document(&format!(
        "{label}{record}{}{rest}",
        string("Request", "Pair")
    ))
}

/// 一条消息：长度加正文。
pub fn framed(body: &[u8]) -> Vec<u8> {
    let mut message = (body.len() as u32).to_be_bytes().to_vec();
    message.extend_from_slice(body);
    message
}

/// 把连接上的字节切分为各条消息的正文。字节不是完整的若干条消息时 panic。
pub fn messages(mut bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut bodies = Vec::new();
    while !bytes.is_empty() {
        let (length, rest) = bytes.split_first_chunk::<4>().expect("长度完整");
        let (body, rest) = rest.split_at(u32::from_be_bytes(*length) as usize);
        bodies.push(body.to_vec());
        bytes = rest;
    }
    bodies
}
