//! 线缆上的设备一侧：主机一端由用例扮演，按复用通道的包核对配对服务的应答。

use box_runtime::cable::{self, tethered, Tethered};
use box_types::stream::ConnId;
use box_types::usb::{self, ToHost};
use box_types::{Input, Instant, Machine, Segments, Strict};
use bytes::BytesMut;
use link_lockdown::wire::PORT;
use link_usbmux::packet::{
    Header, Protocol, Sequence, Tcp, Version, VersionBody, ACK, SYN, TCP_HEADER,
};

const NOW: Instant = Instant::ORIGIN;
/// USB 端口每次传输向状态机拉取的字节数。
const TRANSFER: usize = 16 * 1024;
/// 主机一侧选取的端口。
const HOST: u16 = 1;

/// 由用例扮演主机的线缆上的设备一侧。
struct Plugged {
    device: Strict<Tethered>,
    /// 主机发出的下一个包的序号。
    packets: u16,
    /// 主机在连接上已发送到、已收到的序号。
    sent: u32,
    received: u32,
}

impl Plugged {
    fn feed(&mut self, bytes: &[u8]) {
        let received = usb::Notice::Received(BytesMut::from(bytes));
        self.device.handle(NOW, Input::Below(received));
        assert!(self.device.poll_output(NOW).is_none());
    }

    /// 设备在一次传输中交出的字节。配对服务之上没有其他上层。
    fn pull(&mut self) -> Vec<u8> {
        let mut out = Segments::new();
        let mut nothing = |_conn: ConnId, _budget: usize, _out: &mut Segments| {};
        self.device
            .poll_transmit(NOW, ToHost, TRANSFER, &mut out, &mut nothing);
        assert!(self.device.poll_output(NOW).is_none());
        out.parts().concat()
    }

    /// 主机在连接上发出一个 TCP 包。
    fn tcp(&mut self, flags: u8, payload: &[u8]) {
        let header = Header {
            protocol: Protocol::Tcp,
            sequence: Some(Sequence {
                sent: self.packets,
                received: u16::MAX,
            }),
        };
        self.packets += 1;
        let tcp = Tcp {
            source: HOST,
            destination: PORT,
            sequence: self.sent,
            acknowledgement: self.received,
            flags,
            window: 131_072,
        };
        let mut packet = Vec::new();
        header
            .put(TCP_HEADER + payload.len(), &mut packet)
            .expect("包不超长");
        tcp.put(&mut packet);
        packet.extend_from_slice(payload);
        self.sent += payload.len() as u32;
        self.feed(&packet);
    }

    /// 设备交出的一个 TCP 包的载荷。主机随之记下已收到的序号。
    fn payload(&mut self) -> Vec<u8> {
        let packet = self.pull();
        let (header, body) = Header::parse(&packet, Version::Two).expect("恰好是一个包");
        assert_eq!(header.protocol, Protocol::Tcp);
        let body = &packet[body];
        let (_, payload) = Tcp::parse(body).expect("TCP 头无误");
        let payload = body[payload..].to_vec();
        self.received += payload.len() as u32;
        payload
    }

    /// 主机接入，版本商定为第 2 版，并在配对服务的端口上建立了连接。
    fn connected() -> Self {
        let mut device = Strict::new(tethered([0x6B; cable::KEY]));
        while device.poll_output(NOW).is_some() {}
        device.handle(NOW, Input::Below(usb::Notice::Enabled));
        let mut plugged = Plugged {
            device,
            packets: 0,
            sent: 0,
            received: 0,
        };
        while plugged.device.poll_output(NOW).is_some() {}
        let mut version = Vec::new();
        let first = Header {
            protocol: Protocol::Version,
            sequence: None,
        };
        first
            .put(VersionBody::LENGTH, &mut version)
            .expect("包不超长");
        VersionBody { major: 2, minor: 0 }.put(&mut version);
        plugged.feed(&version);
        plugged.pull();

        plugged.tcp(SYN, &[]);
        assert_eq!(plugged.payload(), b"");
        plugged.sent = 1;
        plugged.received = 1;
        plugged.tcp(ACK, &[]);
        plugged
    }
}

/// 一个请求：长度加正文。`more` 是名称之外的各项，已写成 XML。
fn request(name: &str, more: &str) -> Vec<u8> {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n{more}\
         \t<key>Request</key>\n\t<string>{name}</string>\n</dict>\n</plist>\n"
    );
    let mut message = (body.len() as u32).to_be_bytes().to_vec();
    message.extend_from_slice(body.as_bytes());
    message
}

fn key(name: &str) -> String {
    format!("\t<key>Key</key>\n\t<string>{name}</string>\n")
}

#[test]
fn each_answer_of_the_pairing_service_travels_whole_in_one_packet_with_its_length_in_front() {
    let mut plugged = Plugged::connected();
    let requests = [
        request("QueryType", ""),
        request("GetValue", &key("ProductVersion")),
        request("GetValue", &key("DevicePublicKey")),
        request("GetValue", &key("WiFiAddress")),
        request("Pair", ""),
        request("StartSession", ""),
    ];

    for asked in requests {
        plugged.tcp(ACK, &asked);

        // 主机要求长度的 4 个字节一次到齐：长度与整个正文在同一个包中，其后没有属于该应答的包。
        let payload = plugged.payload();
        let (length, body) = payload.split_first_chunk::<4>().expect("长度完整");
        assert_eq!(u32::from_be_bytes(*length) as usize, body.len());
        assert!(
            body.starts_with(b"<?xml"),
            "{}",
            String::from_utf8_lossy(body)
        );
        assert_eq!(plugged.pull(), b"");
    }
}
