//! 只在开发机上使用的工具：经真实的套接字联调，不需要真实的手机。
//!
//! 有五种用途（见 [`USAGE`]）：
//!
//! - `play`：回放接入、亿连接出。把一段事先编码的码流投到亿连车机上。
//! - `convert`：CarPlay 接入、亿连接出。等待手机接入，邀请亿连车机，把手机的内容转给车机；
//!   配件的身份与已配对的手机保存在给定的目录中；给出 `--announce` 时在网络上公布服务，手机据此找到转接盒；
//!   另在一个端口上提供浏览器接收端（`--browser`，默认提供），以浏览器打开即可观看投屏。
//!   `--protocol carlife` 时以 CarLife 接出：向车机发出数据报，车机由此找到转接盒。
//!   `--phone androidauto` 时手机以 Android Auto 接入：握手所出示的证书与私钥取自 `--identity` 给出的目录；
//!   转接盒等待手机连接，给出 `--dial` 时改为主动连接手机。
//!   `--phone carlife` 时手机以 CarLife 接入：转接盒等待手机发来数据报，然后连接该手机；
//!   `--encryption no` 时不要求手机加密内容。
//! - `phone`：一部虚拟 iPhone。接入转接盒，放映一段码流与一段声音。声音默认是以媒体的用途送出的音调；
//!   `--sound call` 时是一次通话：以通话的用途送出对方的声音，并使用车机的麦克风，收到的麦克风声音
//!   每满一秒写出一行。`--protocol androidauto` 时是一部虚拟的 Android 手机：以 Android Auto 接入转接盒，
//!   放映一段码流与一段音调。`--protocol carlife` 时是一部虚拟 CarLife 手机：在协议规定的端口上等待转接盒
//!   连接，并向转接盒发出数据报，放映一段码流与一段音调。
//! - `car`：一台虚拟亿连车机。等待邀请，反向连接转接盒，接收画面与声音；转接盒请求麦克风的声音期间
//!   送出一段正弦波；给出 `--announce` 时在网络上公布车机的服务，转接盒据此找到它。
//!   `--protocol carlife` 时是一台虚拟 CarLife 车机：等待转接盒发出的数据报，连接发出它的地址。
//! - `identity`：现生成一份自签的身份，写入给定的目录，供 `convert --phone androidauto` 出示。
//!   它只供与虚拟手机联调。
//!
//! 车机可以是真实的车机应用，也可以是 `car`；`phone` 面对的转接盒可以是 `convert`，也可以是装到设备上的
//! 可执行文件。

mod car;
mod convert;
mod forge;
mod options;
mod phone;
mod play;

use std::io;
use std::time::{Duration, Instant};

use box_model::peer::{CarEvent, PhoneEvent};
use box_runtime::journal::{lines, Seen};
use box_runtime::session::Event;

pub use car::{car, carlife_car, service, HOST, INSTANCE};
pub use convert::convert;
pub use forge::forge;
pub use options::{
    role, AndroidPhone, Car, CarLifeCar, CarLifePhone, Convert, Forge, Phone, Play, Role, Toward,
    BROWSER, PACKAGE, PIN, USAGE,
};
pub use phone::{android_phone, carlife_phone, phone};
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

/// 麦克风的声音按 16 千赫、单声道、16 位计，一秒的字节数。
const VOICE_SECOND: usize = 32_000;

/// 虚拟手机收到的车机麦克风的声音中尚未写出的部分：字节数，以及各个采样的绝对值中最大的一个。
#[derive(Default)]
struct Voice {
    bytes: usize,
    peak: u16,
}

impl Voice {
    /// 记入一段声音（16 位、低字节在前）。满一秒时给出说明该秒的一行，此后重新计起。
    fn heard(&mut self, data: &[u8]) -> Option<String> {
        let (samples, _) = data.as_chunks::<2>();
        let levels = samples.iter().map(|sample| i16::from_le_bytes(*sample));
        let loudest = levels.map(i16::unsigned_abs).max().unwrap_or(0);
        self.peak = self.peak.max(loudest);
        self.bytes += data.len();
        if self.bytes < VOICE_SECOND {
            return None;
        }
        let line = format!("麦克风的声音：{} 字节，峰值 {}", self.bytes, self.peak);
        *self = Voice::default();
        Some(line)
    }
}

/// 把虚拟手机观察到的一件事写入 `out`；车机麦克风的声音不逐段写出，记入 `voice`，每满一秒写出一行。
/// 转接盒给出了画面时返回 `true`。
fn observe(out: &mut dyn io::Write, voice: &mut Voice, event: &PhoneEvent) -> bool {
    let line = match event {
        PhoneEvent::Voice(data) => voice.heard(data),
        other => Some(format!("{other:?}")),
    };
    if let Some(line) = line {
        let _ = writeln!(out, "{line}");
    }
    matches!(event, PhoneEvent::Planned { .. })
}

/// 虚拟车机收到的画面中尚未写出的部分。
#[derive(Default)]
struct Showing {
    /// 当前一秒的起点，以及上一帧画面到达的时刻，均自开始运行起计。收到第一帧画面之前没有取值。
    since: Option<(Duration, Duration)>,
    frames: usize,
    bytes: usize,
    /// 相邻两帧画面到达的时刻相差最多的一次。
    widest: Duration,
}

impl Showing {
    /// 记入 `now` 时到达的一帧画面，其中有 `bytes` 个字节。距当前一秒的起点满一秒时给出说明该秒的一行，
    /// 此后自该帧重新计起；与上一帧的间隔计入该帧所在的一秒。
    fn shown(&mut self, now: Duration, bytes: usize) -> Option<String> {
        let (since, last) = self.since.unwrap_or((now, now));
        let full = now - since >= Duration::from_secs(1);
        let line = full.then(|| {
            let widest = self.widest.as_millis();
            format!(
                "画面：{} 帧，{} 字节，相邻两帧至多相隔 {widest} 毫秒",
                self.frames, self.bytes
            )
        });
        if full {
            *self = Showing::default();
        }
        self.since = Some((if full { now } else { since }, now));
        self.frames += 1;
        self.bytes += bytes;
        self.widest = self.widest.max(now - last);
        line
    }
}

/// 把虚拟车机在 `now` 时观察到的一件事写入 `out`：声音不写出；画面不逐帧写出，记入 `showing`，每满一秒写出一行。
/// 收到的是一帧画面时返回 `true`。
fn witness(
    out: &mut dyn io::Write,
    showing: &mut Showing,
    now: Duration,
    event: &CarEvent,
) -> bool {
    let line = match event {
        CarEvent::Picture { data, .. } => showing.shown(now, data.len()),
        CarEvent::Sound { .. } => None,
        other => Some(format!("{other:?}")),
    };
    if let Some(line) = line {
        let _ = writeln!(out, "{line}");
    }
    matches!(event, CarEvent::Picture { .. })
}

/// 命令行工具的全部过程：由 `words`（不含程序名）得出用途与参数并运行，把运行期间得知的事逐行写入 `out`。
///
/// 返回进程的退出码。`play` 与 `convert` 在运行期间有画面送给车机时为 0，`phone` 在转接盒给出过画面时为 0，
/// `car` 在收到过画面时为 0，`identity` 在身份已写出时为 0，否则为 1；参数或码流不可用、或无法运行时为 2，
/// 原因写入 `err`。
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
        Role::Phone(options) => {
            let mut voice = Voice::default();
            phone(options, |event| reached |= observe(out, &mut voice, event))
        }
        Role::AndroidPhone(options) => {
            let mut voice = Voice::default();
            android_phone(options, |event| reached |= observe(out, &mut voice, event))
        }
        Role::CarLifePhone(options) => {
            let mut voice = Voice::default();
            carlife_phone(options, |event| reached |= observe(out, &mut voice, event))
        }
        Role::Forge(options) => forge(options, |line| {
            let _ = writeln!(out, "{line}");
            reached = true;
        }),
        Role::Car(options) => {
            let (mut showing, started) = (Showing::default(), Instant::now());
            car(options, |event| {
                reached |= witness(out, &mut showing, started.elapsed(), event);
            })
        }
        Role::CarLifeCar(options) => {
            let (mut showing, started) = (Showing::default(), Instant::now());
            carlife_car(options, |event| {
                reached |= witness(out, &mut showing, started.elapsed(), event);
            })
        }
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
    use std::time::Duration;

    use box_model::audio::Lane;
    use box_model::capability::{negotiate, SinkOffer, SourceOffer};
    use box_model::peer::CarEvent;
    use box_model::status::Progress;
    use box_runtime::journal::Seen;
    use box_runtime::session::Event;

    use box_model::peer::PhoneEvent;
    use box_model::video::Size;

    use super::{observe, tell, witness, Showing, Voice};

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
    fn of_what_the_phone_sees_only_a_picture_given_counts_and_the_voice_is_summed_up_by_the_second()
    {
        let (mut out, mut voice) = (Vec::new(), Voice::default());
        let planned = PhoneEvent::Planned {
            size: Size {
                width: 1904,
                height: 672,
            },
            frame_rate: 30,
        };
        // 一段 20 毫秒的麦克风的声音：各个采样依次为给出的取值，低字节在前。
        let piece = |levels: [i16; 2]| {
            let samples = levels.iter().cycle().take(320);
            PhoneEvent::Voice(samples.flat_map(|level| level.to_le_bytes()).collect())
        };

        // 转接盒给出画面计入并写出；其他事件写出而不计入。
        assert!(observe(&mut out, &mut voice, &planned));
        assert!(!observe(&mut out, &mut voice, &PhoneEvent::Gone));
        // 麦克风的声音不逐段写出：满一秒时写出一行，其中是该秒的字节数与峰值，此后重新计起。
        assert!(!observe(&mut out, &mut voice, &piece([-32_768, 7])));
        for _ in 0..48 {
            observe(&mut out, &mut voice, &piece([100, -300]));
        }
        let before = out.len();
        observe(&mut out, &mut voice, &piece([100, -300]));
        for _ in 0..50 {
            observe(&mut out, &mut voice, &piece([5, -9]));
        }
        // 不足一秒的部分、不成对的末尾一个字节不写出。
        observe(&mut out, &mut voice, &PhoneEvent::Voice(vec![0xFF; 3]));

        let written = String::from_utf8(out).expect("是文字");
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(
            lines,
            [
                "Planned { size: Size { width: 1904, height: 672 }, frame_rate: 30 }",
                "Gone",
                "麦克风的声音：32000 字节，峰值 32768",
                "麦克风的声音：32000 字节，峰值 9",
            ]
        );
        assert_eq!(
            &written[..before],
            "Planned { size: Size { width: 1904, height: 672 }, frame_rate: 30 }\nGone\n"
        );
    }

    #[test]
    fn of_what_the_car_sees_only_a_picture_counts_and_pictures_are_summed_up_by_the_second() {
        let (mut out, mut showing) = (Vec::new(), Showing::default());
        let mut at = |out: &mut Vec<u8>, millis, event: &CarEvent| {
            witness(out, &mut showing, Duration::from_millis(millis), event)
        };
        let picture = |bytes| CarEvent::Picture {
            keyframe: true,
            data: vec![0x65; bytes],
        };
        let sound = CarEvent::Sound {
            lane: Lane::Media,
            data: vec![0; 4],
        };

        // 画面计入；声音不写出，其他事件写出，二者均不计入。
        assert!(at(&mut out, 5_000, &picture(10)));
        assert!(!at(&mut out, 5_010, &sound));
        assert!(at(&mut out, 5_400, &picture(20)));
        assert!(at(&mut out, 5_999, &picture(30)));
        assert_eq!(out, b"");
        // 自第一帧起满一秒：写出该秒的一行，其中不含此刻到达的一帧。
        at(&mut out, 6_000, &picture(40));
        assert!(!at(&mut out, 6_001, &CarEvent::Gone));
        // 很久没有画面时，间隔计入其后一帧所在的一秒；不足一秒的部分不写出。
        at(&mut out, 9_000, &picture(50));
        at(&mut out, 10_000, &picture(60));

        assert_eq!(
            String::from_utf8(out).expect("是文字"),
            "画面：3 帧，60 字节，相邻两帧至多相隔 599 毫秒\n\
             Gone\n\
             画面：1 帧，40 字节，相邻两帧至多相隔 1 毫秒\n\
             画面：1 帧，50 字节，相邻两帧至多相隔 3000 毫秒\n"
        );
    }
}
