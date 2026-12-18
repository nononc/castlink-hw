//! 只在开发机上使用的工具：经真实的套接字联调，不需要真实的手机。
//!
//! 有四种用途（见 [`USAGE`]）：
//!
//! - `play`：回放接入、亿连接出。把一段事先编码的码流投到亿连车机上。
//! - `convert`：CarPlay 接入、亿连接出。等待手机接入，邀请亿连车机，把手机的内容转给车机；
//!   配件的身份与已配对的手机保存在给定的目录中；给出 `--announce` 时在网络上公布服务，手机据此找到转接盒；
//!   另在一个端口上提供浏览器接收端（`--browser`，默认提供），以浏览器打开即可观看投屏。
//! - `phone`：一部虚拟 iPhone。接入转接盒，放映一段码流与一段声音。
//! - `car`：一台虚拟亿连车机。等待邀请，反向连接转接盒，接收画面与声音；给出 `--announce` 时在网络上
//!   公布车机的服务，转接盒据此找到它。
//!
//! 车机可以是真实的车机应用，也可以是 `car`；`phone` 面对的转接盒可以是 `convert`，也可以是装到设备上的
//! 可执行文件。

mod car;
mod convert;
mod options;
mod phone;
mod play;

use std::io;

use box_model::peer::{CarEvent, PhoneEvent};
use box_runtime::journal::{lines, Seen};
use box_runtime::session::Event;

pub use car::{car, service, HOST, INSTANCE};
pub use convert::convert;
pub use options::{role, Car, Convert, Phone, Play, Role, BROWSER, PACKAGE, PIN, USAGE};
pub use phone::phone;
pub use play::play;

/// 把转接盒运行期间得知的一件事逐行写入 `out`。该事是第一帧画面已交给发往车机的通道时返回 `true`：
/// 计划下达不说明画面已在送达。
fn tell(out: &mut dyn io::Write, seen: Seen) -> bool {
    // 说明无法写出时无从另行报告，退出码已表明结果。
    for line in lines(seen) {
        let _ = writeln!(out, "{line}");
    }
    matches!(seen, Seen::Event(Event::Progress(_)))
}

/// 把虚拟手机观察到的一件事写入 `out`。转接盒给出了画面时返回 `true`。
fn observe(out: &mut dyn io::Write, event: &PhoneEvent) -> bool {
    let _ = writeln!(out, "{event:?}");
    matches!(event, PhoneEvent::Planned { .. })
}

/// 把虚拟车机观察到的一件事写入 `out`：画面与声音不逐一写出。收到的是一帧画面时返回 `true`。
fn witness(out: &mut dyn io::Write, event: &CarEvent) -> bool {
    let media = matches!(event, CarEvent::Picture { .. } | CarEvent::Sound { .. });
    if !media {
        let _ = writeln!(out, "{event:?}");
    }
    matches!(event, CarEvent::Picture { .. })
}

/// 命令行工具的全部过程：由 `words`（不含程序名）得出用途与参数并运行，把运行期间得知的事逐行写入 `out`。
///
/// 返回进程的退出码。`play` 与 `convert` 在运行期间有画面送给车机时为 0，`phone` 在转接盒给出过画面时为 0，
/// `car` 在收到过画面时为 0，否则为 1；参数或码流不可用、或无法运行时为 2，原因写入 `err`。
pub fn run(
    words: impl Iterator<Item = String>,
    out: &mut dyn io::Write,
    err: &mut dyn io::Write,
) -> u8 {
    let role = match role(words) {
        Ok(role) => role,
        Err(reason) => {
            let _ = writeln!(err, "{reason}\n{USAGE}");
            return 2;
        }
    };
    let mut reached = false;
    let ran = match role {
        Role::Play(options) => play(options, |seen| reached |= tell(out, seen)),
        Role::Convert(options) => convert(options, |seen| reached |= tell(out, seen)),
        Role::Phone(options) => phone(options, |event| reached |= observe(out, event)),
        Role::Car(options) => car(options, |event| reached |= witness(out, event)),
    };
    match ran {
        Ok(()) if reached => 0,
        Ok(()) => 1,
        Err(error) => {
            let _ = writeln!(err, "无法运行：{error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use box_model::capability::{negotiate, SinkOffer, SourceOffer};
    use box_model::peer::CarEvent;
    use box_model::status::Progress;
    use box_runtime::journal::Seen;
    use box_runtime::session::Event;

    use super::{tell, witness};

    #[test]
    fn of_what_the_box_learns_only_a_picture_on_its_way_to_the_car_counts() {
        let mut out = Vec::new();
        let plan = negotiate(&SinkOffer::default(), &SourceOffer::default());
        let started = Event::Started(plan.expect("不要求任何内容时总能协商一致"));
        let delivered = Event::Progress(Progress::FirstPicture);

        // 计划下达不说明画面已在送达；两者均写出。
        assert!(!tell(&mut out, Seen::Event(&started)));
        assert!(tell(&mut out, Seen::Event(&delivered)));
        let written = String::from_utf8(out).expect("是文字");
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(
            lines,
            [
                "投屏开始：没有画面；没有声音；不使用麦克风；没有输入",
                "第一帧画面已交给车机"
            ]
        );
    }

    #[test]
    fn of_what_the_car_sees_only_a_picture_counts_and_media_is_not_written_out() {
        let mut out = Vec::new();
        let picture = CarEvent::Picture {
            keyframe: true,
            data: vec![0x65, 0x88],
        };

        // 画面计入而不写出；其他事件写出而不计入。
        assert!(witness(&mut out, &picture));
        assert_eq!(out, b"");
        assert!(!witness(&mut out, &CarEvent::Gone));
        assert_eq!(out, b"Gone\n");
    }
}
