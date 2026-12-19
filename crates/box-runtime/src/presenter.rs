//! 放映：操作一部虚拟手机，把一段事先编码的码流连同一段循环的声音投向转接盒。用于不需要真实手机的联调。
//!
//! 下方是各协议的虚拟手机共用的命令与事件（见 `box_model::peer`），上方只有事件：虚拟手机观察到的每一件事
//! 如实转报，没有命令。
//!
//! 构造之后要求虚拟手机接入。转接盒给出本次投屏的画面之后，画面的大小与码流相同时开始放映：先送出参数集，
//! 再自第一帧起按帧率逐帧送出，放完之后从头循环；有声音时要求开始出声，并按间隔逐段送出，放完之后从头循环。
//! 画面的大小与码流不同时不送出任何内容。转接盒请求关键帧时，立即从第一帧（关键帧）重新开始。
//!
//! 转接盒要求停止时停止送出，有声音时并要求停止出声；此后保持接入，转接盒再次给出画面时重新放映。
//! 连接断开时停止送出，[`REJOIN`] 之后重新接入。
//!
//! 声音可以是通话中对方的声音（[`Presenter::calling`]）：此时不以媒体的用途出声，而是请求使用车机的麦克风，
//! 虚拟手机随即以通话的用途打开声音，各段声音在该路上送出；车机麦克风的声音由虚拟手机上报，如实转报。

use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use box_model::peer::{PhoneCommand, PhoneEvent};
use box_model::video::Size;
use box_types::{Control, Input, InputOf, Instant, Machine, Output, OutputOf};

use crate::replay::{Clip, Reel};

/// 连接断开之后，重新接入之前等待的时间。
pub const REJOIN: Duration = Duration::from_secs(1);

/// 循环播放的一段声音：各段依次送出，放完之后从头循环。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Soundtrack {
    /// 各段采样。
    pub pieces: Vec<Vec<u8>>,
    /// 相邻两段的间隔。
    pub interval: Duration,
}

enum Stage {
    /// 已要求接入，没有放映。
    Waiting,
    /// 正在放映：画面的进度与声音的进度。
    Showing(Reel, Reel),
    /// 连接已断开，到该时刻重新接入。
    Away(Instant),
}

/// 放映的状态机。
pub struct Presenter {
    clip: Clip,
    /// 没有声音，或声音中没有任何一段时没有。
    sound: Option<Soundtrack>,
    /// 声音是通话中对方的声音。
    calling: bool,
    stage: Stage,
    outputs: VecDeque<OutputOf<Presenter>>,
}

impl Presenter {
    pub fn new(clip: Clip, sound: Option<Soundtrack>) -> Self {
        Self::presenting(clip, sound, false)
    }

    /// 同 [`Presenter::new`]，`voice` 是通话中对方的声音：放映时请求使用车机的麦克风，各段声音在通话的
    /// 一路上送出。
    pub fn calling(clip: Clip, voice: Soundtrack) -> Self {
        Self::presenting(clip, Some(voice), true)
    }

    fn presenting(clip: Clip, sound: Option<Soundtrack>, calling: bool) -> Self {
        let mut presenter = Presenter {
            clip,
            sound: sound.filter(|sound| !sound.pieces.is_empty()),
            calling,
            stage: Stage::Waiting,
            outputs: VecDeque::new(),
        };
        presenter.tell(PhoneCommand::Join);
        presenter
    }

    /// 开始或停止出声的命令：声音是通话中对方的声音时，是开始或停止使用车机的麦克风。
    fn sounding(&self, on: bool) -> PhoneCommand {
        match (self.calling, on) {
            (true, _) => PhoneCommand::Listen(on),
            (false, true) => PhoneCommand::SoundStart,
            (false, false) => PhoneCommand::SoundStop,
        }
    }

    fn tell(&mut self, command: PhoneCommand) {
        self.outputs.push_back(Output::Below(command));
    }

    /// 转接盒给出了画面：大小与码流相同时自第一帧起放映，否则不送出任何内容。
    fn plan(&mut self, now: Instant, size: Size) {
        if size != self.clip.size() {
            self.stage = Stage::Waiting;
            return;
        }
        self.tell(PhoneCommand::Configure(self.clip.sets().to_vec()));
        if self.sound.is_some() {
            self.tell(self.sounding(true));
        }
        self.stage = Stage::Showing(Reel::starting(now), Reel::starting(now));
    }

    /// 送出已到应当送出的时刻的一帧画面与一段声音。
    fn show(&mut self, now: Instant) {
        let Stage::Showing(pictures, sounds) = &mut self.stage else {
            return;
        };
        let picture = self.clip.turn(pictures, now);
        let piece = self.sound.as_ref().and_then(|sound| {
            let index = sounds.turn(now, sound.pieces.len(), sound.interval)?;
            Some(sound.pieces[index].clone())
        });
        if let Some((keyframe, data)) = picture {
            let data = data.to_vec();
            self.tell(PhoneCommand::Picture { keyframe, data });
        }
        if let Some(piece) = piece {
            self.tell(PhoneCommand::Sound(piece));
        }
    }

    fn observe(&mut self, now: Instant, event: &PhoneEvent) {
        match event {
            PhoneEvent::Planned { size, .. } => self.plan(now, *size),
            PhoneEvent::KeyframeAsked => {
                if let Stage::Showing(pictures, _) = &mut self.stage {
                    *pictures = Reel::starting(now);
                }
            }
            PhoneEvent::Stopped => {
                if matches!(self.stage, Stage::Showing(..)) && self.sound.is_some() {
                    self.tell(self.sounding(false));
                }
                self.stage = Stage::Waiting;
            }
            PhoneEvent::Gone => self.stage = Stage::Away(now + REJOIN),
            _ => {}
        }
    }
}

impl Machine for Presenter {
    type Down = Control<PhoneCommand, PhoneEvent>;
    type Up = Control<Infallible, PhoneEvent>;
    type Job = Infallible;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Below(event) => {
                self.observe(now, &event);
                self.outputs.push_back(Output::Above(event));
            }
            Input::Tick => {
                if matches!(self.stage, Stage::Away(at) if at <= now) {
                    self.stage = Stage::Waiting;
                    self.tell(PhoneCommand::Join);
                }
            }
        }
        self.show(now);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        match &self.stage {
            Stage::Waiting => None,
            Stage::Showing(pictures, sounds) => match &self.sound {
                Some(_) => Some(pictures.due().min(sounds.due())),
                None => Some(pictures.due()),
            },
            Stage::Away(at) => Some(*at),
        }
    }
}
