//! 声音通路的基准：一路以 Opus 传送的通话在两个方向上各自的开销。
//!
//! 手机发来的一包依次经过解密与解码；车机麦克风的一包采样依次经过编码与加密。[`sound`] 按设备上的方式
//! 把各步连接起来，送入合成的语音，度量每包的耗时与内存分配的次数。

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use audio_coding::{frames_per_packet, Decoder, Encoder, FRAME};
use box_budget::measure;
use box_types::Pool;
use bytes::{BufMut, BytesMut};
use proto_carplay::audio::{opus_bitrate, Receiver, Sender, SMALLEST};

/// 基准所度量的各种采样率：通话与语音助手所用的两种，以及提示音所用的一种。
pub const RATES: [u32; 3] = [16_000, 24_000, 48_000];

/// 派生密钥所用的共享值与流的编号：只用于基准。
const SHARED: &[u8] = b"box-bench";
const CONNECTION: u64 = 2;
/// 存放数据报的池中每个块的容量。
const BLOCK: usize = 64 * 1024;

/// 合成的语音（16 位、低字节在前、单声道）：若干个谐波叠加，基频与响度缓慢起伏，另有少量噪声。
/// `packets` 是包数，每包 20 毫秒。
pub fn speech(sample_rate: u32, packets: usize) -> Vec<u8> {
    let frames = packets * frames_per_packet(sample_rate) as usize;
    let rate = sample_rate as f32;
    let (mut turns, mut noise) = (0.0f32, 1u32);
    let mut sound = Vec::with_capacity(frames * 2);
    for frame in 0..frames {
        let seconds = frame as f32 / rate;
        // 基频在 90 与 150 Hz 之间起伏，每秒约四个音节。
        let pitch = 120.0 + 30.0 * (TAU * 0.7 * seconds).sin();
        turns = (turns + pitch / rate).fract();
        let harmonics = (1..=8).map(|order| (TAU * order as f32 * turns).sin() / order as f32);
        let loudness = (0.5 + 0.5 * (TAU * 2.1 * seconds).sin()).max(0.0);
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let hiss = (noise >> 16) as f32 / 65_536.0 - 0.5;
        let sample = 6_000.0 * loudness * harmonics.sum::<f32>() + 300.0 * hiss;
        sound.extend_from_slice(&(sample as i16).to_le_bytes());
    }
    sound
}

/// 一个方向上度量的结果。
struct Measured {
    total: Duration,
    worst: Duration,
    allocations: u64,
}

impl Measured {
    /// 对各包依次执行 `step` 并逐包计时。
    fn of<T>(items: &[T], mut step: impl FnMut(&T)) -> Measured {
        let (mut total, mut worst) = (Duration::ZERO, Duration::ZERO);
        let ((), usage) = measure(|| {
            for item in items {
                let began = Instant::now();
                step(item);
                let taken = began.elapsed();
                total += taken;
                worst = worst.max(taken);
            }
        });
        Measured {
            total,
            worst,
            allocations: usage.allocations,
        }
    }

    /// 写成一行：`name` 是该方向的各步。
    fn line(&self, name: &str, packets: usize) -> String {
        let each = self.total.as_secs_f64() / packets as f64;
        format!(
            "{name}每包平均 {:.1} 微秒，最慢的一包 {:.1} 微秒，按实际速率运行时占用一个核的 {:.2}%",
            each * 1e6,
            self.worst.as_secs_f64() * 1e6,
            each / FRAME.as_secs_f64() * 100.0
        )
    }
}

/// 以 `seconds` 秒合成的语音度量采样率为 `sample_rate` 的一路通话，其中开头 `warm_up` 秒用于预热、
/// 不计入结果；返回逐行的结果。
///
/// 内存分配的次数由 [`box_budget::measure`] 取得：进程以计量的分配器为全局分配器时才有数值。
pub fn sound(sample_rate: u32, seconds: u64, warm_up: u64) -> Vec<String> {
    let per_second = (Duration::from_secs(1).as_millis() / FRAME.as_millis()) as u64;
    let (all, warming) = (
        (seconds * per_second) as usize,
        (warm_up * per_second) as usize,
    );
    let bitrate = opus_bitrate(sample_rate);
    let step = frames_per_packet(sample_rate);
    let coder = || Encoder::new(sample_rate, 1, bitrate).expect("有接受该采样率的编码器");
    let voice = speech(sample_rate, all);

    // 手机一侧：把语音编码并加密，得到配件收到的各包。
    let (mut phone, mut sealer) = (coder(), Sender::phone(SHARED, CONNECTION));
    let pieces: Vec<&[u8]> = voice.chunks_exact(phone.frame_bytes()).collect();
    let mut packet = Vec::new();
    let mut arriving = |piece: &&[u8]| {
        packet.clear();
        phone.encode(piece, &mut packet).expect("恰为一包的采样");
        let sealed = sealer.seal(&packet, step, &mut BytesMut::new());
        sealed.expect("可以封装")
    };
    let arrived: Vec<BytesMut> = pieces.iter().map(&mut arriving).collect();

    // 配件一侧的两个方向。与设备上相同，数据报读入池中的缓冲区，发出的包同样取自池中。
    let (mut read, mut written) = (Pool::new(BLOCK), Pool::new(BLOCK));
    let mut opener = Receiver::new(SHARED, CONNECTION);
    let mut decoder = Decoder::new(sample_rate, 1).expect("有给出该采样率的解码器");
    let mut heard = Vec::with_capacity(phone.frame_bytes());
    let mut hear = |datagram: &BytesMut| {
        let buffer = read.reserve(datagram.len());
        buffer.put_slice(datagram);
        let opened = opener.open(buffer.split()).expect("可以解密");
        heard.clear();
        decoder
            .decode(&opened.payload, &mut heard)
            .expect("可以解码");
    };
    let (mut encoder, mut microphone) = (coder(), Sender::microphone(SHARED, CONNECTION));
    let mut coded = Vec::with_capacity(audio_coding::MOST_PACKET);
    let mut speak = |piece: &&[u8]| {
        coded.clear();
        encoder.encode(piece, &mut coded).expect("恰为一包的采样");
        let out = written.reserve(SMALLEST + coded.len());
        microphone.seal(&coded, step, out).expect("可以封装");
    };
    arrived[..warming].iter().for_each(&mut hear);
    pieces[..warming].iter().for_each(&mut speak);
    let packets = all - warming;
    let hearing = Measured::of(&arrived[warming..], hear);
    let speaking = Measured::of(&pieces[warming..], speak);

    let bytes: usize = arrived[warming..].iter().map(BytesMut::len).sum();
    vec![
        format!(
            "声音：Opus，{sample_rate} Hz 单声道，每包 {} 毫秒，计入 {packets} 包，数据报平均 {} 字节",
            FRAME.as_millis(),
            bytes / packets.max(1)
        ),
        hearing.line("解密并解码", packets),
        speaking.line("编码并加密", packets),
        format!(
            "每包分配内存：解密并解码 {:.3} 次，编码并加密 {:.3} 次",
            hearing.allocations as f64 / packets as f64,
            speaking.allocations as f64 / packets as f64
        ),
    ]
}
