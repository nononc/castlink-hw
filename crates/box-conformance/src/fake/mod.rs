//! 虚构的协议。
//!
//! | 名称 | 类别 | 连接方向 | 能力何时得知 | 特点 |
//! | --- | --- | --- | --- | --- |
//! | [`orchid`] | 内容源 | 手机连接转接盒 | 开始时即已知，画面可为任意尺寸 | 推送；媒体声音与压低；接受触控；跟随车机的明暗、是否显示、能否出声 |
//! | [`tulip`] | 内容源 | 手机连接转接盒 | 手机报到时才得知，画面只有固定的几种尺寸 | 推送；播报声音；接受按键与旋钮；使用车机的麦克风；定时发送心跳 |
//! | [`maple`] | 接收端 | 车机连接转接盒 | 车机报到时才得知，只接受一种尺寸 | 车机逐帧请求；发送触控与麦克风的声音；报告某一路能否出声 |
//! | [`cedar`] | 接收端 | 转接盒连接车机，连接失败时稍后重试 | 车机应答时才得知，有几种尺寸可选 | 推送；压低媒体的音量；发送明暗、是否显示、旋钮与按键 |
//!
//! 各个虚拟手机、虚拟车机使用 [`peer`](box_model::peer) 中的命令与事件。

pub mod cedar;
pub mod maple;
pub mod orchid;
pub mod tulip;

use box_model::audio::{Format, Lane};
use box_model::input::{Key, Phase};
use box_model::video::Size;
use bytes::Buf;

fn phase_code(phase: Phase) -> u8 {
    match phase {
        Phase::Began => 0,
        Phase::Moved => 1,
        Phase::Ended => 2,
        Phase::Cancelled => 3,
    }
}

fn phase_of(code: u8) -> Option<Phase> {
    [Phase::Began, Phase::Moved, Phase::Ended, Phase::Cancelled]
        .into_iter()
        .find(|phase| phase_code(*phase) == code)
}

fn lane_code(lane: Lane) -> u8 {
    match lane {
        Lane::Media => 0,
        Lane::Guidance => 1,
        Lane::Voice => 2,
        Lane::Call => 3,
    }
}

fn lane_of(code: u8) -> Option<Lane> {
    Lane::ALL.into_iter().find(|lane| lane_code(*lane) == code)
}

const KEYS: [Key; 3] = [Key::Back, Key::Home, Key::Select];

fn key_code(key: Key) -> Option<u8> {
    KEYS.iter()
        .position(|known| *known == key)
        .map(|at| at as u8)
}

fn key_of(code: u8) -> Option<Key> {
    KEYS.get(usize::from(code)).copied()
}

/// 画面大小与帧率：宽、高各 2 字节，帧率 1 字节。
fn put_plan(size: Size, frame_rate: u8) -> [u8; 5] {
    let [w0, w1] = size.width.to_be_bytes();
    let [h0, h1] = size.height.to_be_bytes();
    [w0, w1, h0, h1, frame_rate]
}

fn get_size(body: &mut impl Buf) -> Option<Size> {
    Some(Size {
        width: body.try_get_u16().ok()?,
        height: body.try_get_u16().ok()?,
    })
}

/// 声音的格式：采样率 4 字节，声道数 1 字节。
fn put_format(format: Format) -> [u8; 5] {
    let [r0, r1, r2, r3] = format.sample_rate.to_be_bytes();
    [r0, r1, r2, r3, format.channels]
}

fn get_format(body: &mut impl Buf) -> Option<Format> {
    Some(Format {
        sample_rate: body.try_get_u32().ok()?,
        channels: body.try_get_u8().ok()?,
    })
}

#[cfg(test)]
mod testing {
    use std::net::{Ipv4Addr, SocketAddr};

    use box_model::audio::PerLane;
    use box_model::capability::{Plan, VideoPlan};
    use box_model::input::InputKinds;
    use box_model::video::{Codec, Size};
    use box_types::stream::{ConnId, Notice, Request, Streams};
    use box_types::{Input, Instant, Machine, Output, RequestOf, Segments, Strict, Top};
    use bytes::BytesMut;

    /// 一条种类为 `kind`、正文为 `body` 的消息在线上的字节。
    pub(super) fn message(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut message = vec![kind];
        message.extend_from_slice(&(body.len() as u16).to_be_bytes());
        message.extend_from_slice(body);
        message
    }

    /// 一份只有画面的计划。
    pub(super) fn plan() -> Plan {
        Plan {
            video: Some(VideoPlan {
                codec: Codec::H264,
                size: Size {
                    width: 1280,
                    height: 720,
                },
                frame_rate: 30,
            }),
            audio: PerLane::default(),
            microphone: Vec::new(),
            inputs: InputKinds::default(),
        }
    }

    const CONN: ConnId = ConnId(1);

    fn drain<M: Machine<Down = Streams>>(machine: &mut Strict<M>) -> Vec<Request> {
        std::iter::from_fn(|| machine.poll_output(Instant::ORIGIN))
            .filter_map(|output| match output {
                Output::Below(request) => Some(request),
                _ => None,
            })
            .collect()
    }

    fn feed<M: Machine<Down = Streams>>(machine: &mut Strict<M>, bytes: &[u8]) {
        let bytes = BytesMut::from(bytes);
        machine.handle(
            Instant::ORIGIN,
            Input::Below(Notice::Data { conn: CONN, bytes }),
        );
        drain(machine);
    }

    /// 由 `fresh` 构造的端点建立一条连接（它监听时视为有对端接入，它发起连接时视为连接成功），接收 `opening`，
    /// 执行 `requests`，然后接收一条短消息：种类取遍 0 到 255，正文取若干种长度与内容。
    /// 无论是哪一条消息，端点都不 panic，它自身的条件也不被破坏。
    pub(super) fn survives_any_short_message<M>(
        fresh: impl Fn() -> M,
        opening: &[u8],
        requests: impl Fn() -> Vec<RequestOf<M::Up>>,
    ) where
        M: Machine<Down = Streams>,
        M::Up: box_types::Boundary<Lane: box_types::Never>,
    {
        for kind in 0..=u8::MAX {
            for len in 0..7 {
                for fill in [0x00, 0x01, 0xFF] {
                    let mut machine = Strict::new(fresh());
                    let connected = drain(&mut machine)
                        .into_iter()
                        .find_map(|request| match request {
                            Request::Listen { port } => Some(Notice::Accepted {
                                port,
                                conn: CONN,
                                from: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
                            }),
                            Request::Connect { request, .. } => Some(Notice::Connected {
                                request,
                                conn: CONN,
                            }),
                            _ => None,
                        })
                        .expect("端点开始时应当监听或发起连接");
                    machine.handle(Instant::ORIGIN, Input::Below(connected));
                    drain(&mut machine);
                    feed(&mut machine, opening);
                    for request in requests() {
                        machine.handle(Instant::ORIGIN, Input::Above(request));
                        drain(&mut machine);
                    }

                    feed(&mut machine, &message(kind, &vec![fill; len]));
                    machine.poll_transmit(
                        Instant::ORIGIN,
                        CONN,
                        usize::from(u16::MAX),
                        &mut Segments::new(),
                        &mut Top,
                    );
                    drain(&mut machine);
                }
            }
        }
    }
}
