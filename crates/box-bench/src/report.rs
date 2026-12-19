//! 基准的运行：以合成的画面流驱动画面通路，逐行说明每帧的开销；其后是声音通路在各种采样率之下每包的开销。

use std::io;
use std::time::{Duration, Instant};

use box_budget::measure;
use bytes::BytesMut;
use proto_carplay::screen::Key;

use crate::{sound, Error, Path, Shape, Stream, Tuning, RATES};

/// 命令行工具用于预热的秒数：读缓冲更换过几轮块之后，画面通路所用的内存才全部分配完毕。
pub const WARM_UP_SECONDS: u64 = 10;
/// 命令行上没有给出秒数时，合成画面流的时长。
pub const SECONDS: u64 = 30;

/// 命令行上给出的秒数：没有给出时为 [`SECONDS`]；不是整数、或不大于预热的秒数 `warm_up` 时为 `None`。
pub fn seconds(argument: Option<&str>, warm_up: u64) -> Option<u64> {
    match argument.map(str::parse::<u64>) {
        None => Some(SECONDS),
        Some(Ok(seconds)) if seconds > warm_up => Some(seconds),
        Some(_) => None,
    }
}

/// 以 `seconds` 秒的合成画面流驱动画面通路，其中开头 `warm_up` 秒用于预热、不计入结果；返回逐行的结果。
///
/// 内存分配的次数由 [`box_budget::measure`] 取得：进程以计量的分配器为全局分配器时才有数值。
pub fn bench(
    shape: Shape,
    tuning: Tuning,
    seconds: u64,
    warm_up: u64,
) -> Result<Vec<String>, Error> {
    let key = Key::derive(b"box-bench", 1);
    let mut stream = Stream::new(shape, &key);
    let mut opening = BytesMut::new();
    stream.configuration(&mut opening);
    let rate = u64::from(shape.frames_per_second);
    let records: Vec<BytesMut> = (0..seconds * rate)
        .map(|_| {
            let mut record = BytesMut::new();
            stream.frame(&mut record);
            record
        })
        .collect();
    let (warming, measuring) = records.split_at((warm_up * rate) as usize);

    let mut path = Path::new(&key, tuning);
    let mut discard = |_: &box_types::Segments| {};
    path.feed(&opening, &mut discard)?;
    for record in warming {
        path.feed(record, &mut discard)?;
    }
    let before = path.stats();

    let mut worst = Duration::ZERO;
    let started = Instant::now();
    let (outcome, usage) = measure(|| {
        measuring.iter().try_for_each(|record| {
            let frame_started = Instant::now();
            let fed = path.feed(record, &mut discard);
            worst = worst.max(frame_started.elapsed());
            fed
        })
    });
    let elapsed = started.elapsed();
    outcome?;
    let after = path.stats();

    let measured = after.frames - before.frames;
    let bytes_in = after.bytes_in - before.bytes_in;
    let per_frame = elapsed / measured as u32;
    let real_time_share = per_frame.as_secs_f64() * f64::from(shape.frames_per_second) * 100.0;
    Ok(vec![
        format!(
            "画面流：每秒 {} 帧，{:.1} Mbit/s，每 {} 帧一个关键帧",
            shape.frames_per_second,
            f64::from(shape.bits_per_second) / 1e6,
            shape.keyframe_interval
        ),
        format!(
            "读入每次 {} 字节，读缓冲每块 {} KiB，复用通道每包载荷 {} 字节",
            tuning.read,
            tuning.block / 1024,
            tuning.payload
        ),
        format!(
            "计入 {measured} 帧，读入 {:.1} MB，发出 {} 个包",
            bytes_in as f64 / 1e6,
            after.packets - before.packets
        ),
        format!(
            "每帧平均 {:.1} 微秒，最慢的一帧 {:.1} 微秒",
            per_frame.as_secs_f64() * 1e6,
            worst.as_secs_f64() * 1e6
        ),
        format!("按实际帧率运行时占用一个核的 {real_time_share:.2}%"),
        format!(
            "吞吐 {:.0} MB/s",
            bytes_in as f64 / 1e6 / elapsed.as_secs_f64()
        ),
        format!(
            "每帧分配内存 {:.3} 次，读入之后被复制的字节占 {:.2}%，读缓冲 {} 块",
            usage.allocations as f64 / measured as f64,
            (after.copied - before.copied) as f64 * 100.0 / bytes_in as f64,
            after.blocks
        ),
    ])
}

/// 命令行工具的全部过程：`argument` 是命令行上给出的秒数，`warm_up` 是预热的秒数。结果逐行写入 `out`：
/// 先是画面通路，再是声音通路在 [`RATES`] 中各种采样率之下的结果。
/// 返回进程的退出码：正常时为 0；秒数不可用时为 2，画面通路出错时为 1，原因写入 `err`。
pub fn run(
    argument: Option<&str>,
    warm_up: u64,
    out: &mut dyn io::Write,
    err: &mut dyn io::Write,
) -> u8 {
    // 说明无法写出时无从另行报告，退出码已表明结果。
    let Some(seconds) = seconds(argument, warm_up) else {
        let _ = writeln!(err, "用法：box-bench [秒数]，秒数大于 {warm_up}");
        return 2;
    };
    match bench(Shape::TYPICAL, Tuning::DEFAULT, seconds, warm_up) {
        Ok(lines) => {
            let sounds = RATES.map(|rate| sound(rate, seconds, warm_up));
            for line in lines.into_iter().chain(sounds.into_iter().flatten()) {
                let _ = writeln!(out, "{line}");
            }
            0
        }
        Err(error) => {
            let _ = writeln!(err, "画面通路出错：{error}");
            1
        }
    }
}
