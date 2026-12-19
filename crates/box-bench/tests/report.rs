//! 基准的命令行工具：秒数的读取、结果的各行、退出码。

use box_bench::{
    bench, run, seconds, sound, speech, Shape, Tuning, RATES, SECONDS, WARM_UP_SECONDS,
};
use box_budget::MeteredAllocator;

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

#[test]
fn the_seconds_default_to_thirty_and_must_exceed_the_warm_up() {
    assert_eq!((SECONDS, WARM_UP_SECONDS), (30, 10));
    assert_eq!(seconds(None, 10), Some(30));
    assert_eq!(seconds(Some("11"), 10), Some(11));
    assert_eq!(seconds(Some("600"), 10), Some(600));
    for unusable in ["10", "0", "-5", "ten", "", "11.5"] {
        assert_eq!(seconds(Some(unusable), 10), None, "{unusable}");
    }
    assert_eq!(seconds(Some("2"), 1), Some(2));
}

/// 每一行开头固定的文字之后是随机器而定的数值。
fn begins(lines: &[String], index: usize, with: &str) {
    assert!(
        lines[index].starts_with(with),
        "第 {index} 行：{}",
        lines[index]
    );
}

#[test]
fn the_result_names_the_stream_the_tuning_and_what_was_counted() {
    let shape = Shape {
        frames_per_second: 25,
        bits_per_second: 2_000_000,
        keyframe_interval: 25,
    };
    let tuning = Tuning {
        read: 1_460,
        block: 256 * 1024,
        payload: 4_000,
    };

    let lines = bench(shape, tuning, 3, 1).expect("合成的画面流可以通过画面通路");

    assert_eq!(lines.len(), 7);
    assert_eq!(
        lines[0],
        "画面流：每秒 25 帧，2.0 Mbit/s，每 25 帧一个关键帧"
    );
    assert_eq!(
        lines[1],
        "读入每次 1460 字节，读缓冲每块 256 KiB，复用通道每包载荷 4000 字节"
    );
    // 三秒之中最初的一秒用于预热：计入两秒，即五十帧，约半兆字节。
    begins(&lines, 2, "计入 50 帧，读入 0.5 MB，发出 ");
    begins(&lines, 3, "每帧平均 ");
    begins(&lines, 4, "按实际帧率运行时占用一个核的 ");
    begins(&lines, 5, "吞吐 ");
    // 预热只有一秒时内存尚未全部分配完毕，分配的次数不为零；稳定之后不再分配，另有用例核对。
    begins(&lines, 6, "每帧分配内存 0.");
}

#[test]
fn the_tool_writes_the_result_and_exits_with_zero() {
    let (mut out, mut err) = (Vec::new(), Vec::new());

    let code = run(Some("2"), 1, &mut out, &mut err);

    assert_eq!((code, err.as_slice()), (0, &b""[..]));
    let out = String::from_utf8(out).expect("是文字");
    let lines: Vec<String> = out.lines().map(str::to_owned).collect();
    // 画面通路七行，其后每种采样率的声音各四行。
    assert_eq!(lines.len(), 7 + 4 * 3);
    assert_eq!(
        lines[0],
        "画面流：每秒 30 帧，8.0 Mbit/s，每 60 帧一个关键帧"
    );
    begins(&lines, 2, "计入 30 帧，");
    assert_eq!(RATES, [16_000, 24_000, 48_000]);
    for (index, rate) in RATES.into_iter().enumerate() {
        let counted = format!("声音：Opus，{rate} Hz 单声道，每包 20 毫秒，计入 50 包，");
        begins(&lines, 7 + 4 * index, &counted);
    }
}

#[test]
fn the_result_for_sound_names_the_format_what_was_counted_and_both_directions() {
    let lines = sound(16_000, 3, 1);

    assert_eq!(lines.len(), 4);
    // 三秒之中最初的一秒用于预热：计入两秒，即一百包。
    let counted = "声音：Opus，16000 Hz 单声道，每包 20 毫秒，计入 100 包，数据报平均 ";
    begins(&lines, 0, counted);
    // 每秒 32 千比特时一包约 80 字节，封装另占 36 字节。
    let bytes = lines[0][counted.len()..].trim_end_matches(" 字节");
    let bytes: usize = bytes.parse().expect("是整数");
    assert!((90..140).contains(&bytes), "{bytes}");
    begins(&lines, 1, "解密并解码每包平均 ");
    begins(&lines, 2, "编码并加密每包平均 ");
    // 一行之中的三个数：平均的微秒数，最慢一包的微秒数，占用一个核的百分比。
    let numbers = |line: &String| -> [f64; 3] {
        let parts = line.split(|at: char| !(at.is_ascii_digit() || at == '.'));
        let numbers: Vec<f64> = parts.filter_map(|part| part.parse().ok()).collect();
        numbers.try_into().expect("应当恰有三个数")
    };
    for line in &lines[1..3] {
        assert!(
            line.contains(" 微秒，最慢的一包 ") && line.ends_with('%'),
            "{line}"
        );
        let [average, worst, share] = numbers(line);
        assert!(average > 0.0 && worst >= average, "{line}");
        // 每包 20 毫秒：平均 200 微秒即占用一个核的百分之一。
        assert!((share - average / 200.0).abs() < 0.011, "{line}");
    }
    // 解码远比编码省时。
    assert!(numbers(&lines[1])[0] < numbers(&lines[2])[0], "{lines:?}");
    // 解密给出载荷时分配一次；加密复制载荷、给出密文、拼成一包，共三次。编码与解码本身不分配。
    assert_eq!(
        lines[3],
        "每包分配内存：解密并解码 1.000 次，编码并加密 3.000 次"
    );
}

#[test]
fn the_speech_fed_to_the_sound_path_is_whole_packets_that_rise_and_fall() {
    let voice = speech(16_000, 50);

    assert_eq!(voice.len(), 50 * 320 * 2);
    let (pairs, _) = voice.as_chunks::<2>();
    let samples: Vec<i32> = pairs
        .iter()
        .map(|pair| i32::from(i16::from_le_bytes(*pair)))
        .collect();
    // 没有削顶，也不是静音；各包的响度不同。
    let peak = samples.iter().map(|sample| sample.abs()).max();
    assert!(
        peak.is_some_and(|peak| (3_000..20_000).contains(&peak)),
        "{peak:?}"
    );
    let loudness = |packet: &[i32]| packet.iter().map(|sample| sample.abs()).sum::<i32>() / 320;
    let loudness: Vec<i32> = samples.chunks(320).map(loudness).collect();
    let (quietest, loudest) = (loudness.iter().min(), loudness.iter().max());
    assert!(
        loudest > quietest.map(|quietest| quietest * 4).as_ref(),
        "{loudness:?}"
    );
    // 采样率不同时每包的采样数随之不同。
    assert_eq!(speech(48_000, 2).len(), 2 * 960 * 2);
}

#[test]
fn with_unusable_seconds_the_tool_says_how_it_is_used_and_exits_with_two() {
    for unusable in ["10", "soon"] {
        let (mut out, mut err) = (Vec::new(), Vec::new());

        let code = run(Some(unusable), 10, &mut out, &mut err);

        assert_eq!((code, out.as_slice()), (2, &b""[..]));
        assert_eq!(
            String::from_utf8(err).expect("是文字"),
            "用法：box-bench [秒数]，秒数大于 10\n"
        );
    }
}

#[test]
fn an_error_anywhere_on_the_path_is_told_in_the_words_of_the_step_it_came_from() {
    use box_bench::Error;
    use link_usbmux::packet;
    use proto_carplay::screen;
    use proto_easyconn::video;

    for (error, said) in [
        (
            Error::Screen(screen::Error::Authentication),
            "画面流的校验不符",
        ),
        (
            Error::Video(video::Error::TooLarge),
            "帧体超出长度字段的范围",
        ),
        (Error::Packet(packet::Error::TooLarge), "包超过长度上限"),
    ] {
        assert_eq!(error.to_string(), said);
    }
}
