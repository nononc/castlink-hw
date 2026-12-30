use std::fmt;

use box_types::{stream, usb, Pool, Segments};
use bytes::BufMut;
use link_usbmux::packet::{self, tcp_headers, Sequence, Tcp, ACK};
use proto_carplay::screen::{self, Decoder, Item, Key};
use proto_easyconn::video;

/// 画面通路上可调整的参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tuning {
    /// 一次从网络读入的字节数。
    pub read: usize,
    /// 读缓冲的块的大小。
    pub block: usize,
    /// 复用通道上一个包的载荷的字节数。
    pub payload: usize,
}

impl Tuning {
    /// 设备上的取值：读入与读缓冲的块同字节流的端口一致，一个包连同复用通道的包头（16 字节）与
    /// TCP 头（20 字节）恰为 USB 上的一次传输。
    pub const DEFAULT: Tuning = Tuning {
        read: stream::MAX_READ,
        block: stream::MAX_READ,
        payload: usb::MAX_TRANSFER - 36,
    };
}

/// 画面通路上任何一步的错误。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Screen(screen::Error),
    Video(video::Error),
    Packet(packet::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Screen(error) => error.fmt(formatter),
            Error::Video(error) => error.fmt(formatter),
            Error::Packet(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for Error {}

/// 自创建起累计的数目。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// 解出并发出的帧数。
    pub frames: u64,
    /// 收到的参数集的次数。
    pub parameter_sets: u64,
    /// 读入的字节数。
    pub bytes_in: u64,
    /// 发出的字节数，含各层的头。
    pub bytes_out: u64,
    /// 发出的包数。
    pub packets: u64,
    /// 读入之后被复制过的字节数。
    pub copied: u64,
    /// 读缓冲占用的块数。
    pub blocks: usize,
}

/// 一帧画面在转接盒中经过的通路。
pub struct Path {
    tuning: Tuning,
    reads: Pool,
    decoder: Decoder,
    headers: Pool,
    /// 已封装、尚未切分为包的一帧。
    frame: Segments,
    /// 正在组装的包。
    packet: Segments,
    /// 复用通道中该连接已发出的字节数，即下一个包的 TCP 序号。
    sent: u32,
    stats: Stats,
}

/// 车机的亿连在复用通道上连接的画面端口，以及主机一侧的端口。
const VIDEO_PORT: u16 = 10710;
const HOST_PORT: u16 = 1;

impl Path {
    pub fn new(key: &Key, tuning: Tuning) -> Self {
        Path {
            tuning,
            reads: Pool::new(tuning.block),
            decoder: Decoder::new(key),
            headers: Pool::new(4096),
            frame: Segments::new(),
            packet: Segments::new(),
            sent: 0,
            stats: Stats::default(),
        }
    }

    pub fn stats(&self) -> Stats {
        Stats {
            copied: self.decoder.copied(),
            blocks: self.reads.blocks(),
            ..self.stats
        }
    }

    /// 送入从网络读到的字节，与设备上相同，每次读入 [`Tuning::read`] 字节。
    /// 每组装完成一个复用通道的包，即交给 `send`。
    pub fn feed(&mut self, wire: &[u8], send: &mut impl FnMut(&Segments)) -> Result<(), Error> {
        for read in wire.chunks(self.tuning.read.max(1)) {
            let buffer = self.reads.reserve(read.len());
            buffer.put_slice(read);
            self.decoder.push(buffer.split());
            self.stats.bytes_in += read.len() as u64;
            while let Some(item) = self.decoder.poll().map_err(Error::Screen)? {
                match item {
                    Item::ParameterSets { .. } => self.stats.parameter_sets += 1,
                    Item::Frame(access_unit) => {
                        video::frame(&access_unit, &mut self.headers, &mut self.frame)
                            .map_err(Error::Video)?;
                        self.stats.frames += 1;
                        self.send_frame(send)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// 把已封装的一帧切分为复用通道的包，逐个发出。
    fn send_frame(&mut self, send: &mut impl FnMut(&Segments)) -> Result<(), Error> {
        while !self.frame.is_empty() {
            self.packet.clear();
            let payload = self.frame.transfer(self.tuning.payload, &mut self.packet);
            let tcp = Tcp {
                source: VIDEO_PORT,
                destination: HOST_PORT,
                sequence: self.sent,
                acknowledgement: 0,
                flags: ACK,
                window: 131_072,
            };
            let sequence = Sequence {
                sent: self.stats.packets as u16,
                received: 0,
            };
            let headers = tcp_headers(Some(sequence), &tcp, payload, &mut self.headers)
                .map_err(Error::Packet)?;
            self.packet.insert(0, headers);
            send(&self.packet);
            self.sent = self.sent.wrapping_add(payload as u32);
            self.stats.packets += 1;
            self.stats.bytes_out += self.packet.bytes() as u64;
        }
        Ok(())
    }
}
