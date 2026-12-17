//! 基准的命令行工具：秒数的读取、结果的各行、退出码。

use box_bench::{bench, run, seconds, Shape, Tuning, SECONDS, WARM_UP_SECONDS};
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
    assert_eq!(lines.len(), 7);
    assert_eq!(
        lines[0],
        "画面流：每秒 30 帧，8.0 Mbit/s，每 60 帧一个关键帧"
    );
    begins(&lines, 2, "计入 30 帧，");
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
