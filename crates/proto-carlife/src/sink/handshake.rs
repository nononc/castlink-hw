//! 命令通道上的各步：版本、设备信息、认证、内容加密、车机的各项功能与显示区域，以及会话下达的计划。

use box_model::audio::Lane;
use box_model::capability::Plan;
use box_model::endpoint::{Content, Feedback, SinkNotice};
use box_model::status::EndReason;
use box_model::video::VideoConfig;
use box_types::Instant;
use bytes::Bytes;

use crate::auth;
use crate::car::{self, Profile};
use crate::cipher::Cipher;
use crate::key;
use crate::message::{
    self, car as from_car, phone, Device, Encoder, Feature, FrameRate, Matched, Module, Version,
};
use crate::wire::Channel;

use super::{Secrecy, Sink, BEAT, FEATURES_WITHIN};

/// 车机的消息不合协议。
const BROKEN: EndReason = EndReason::Internal;

impl Sink {
    /// 命令通道上车机发来一条消息。协议的版本相符之前，其他消息不予理会；未知的消息一律略过。
    pub(super) fn command(&mut self, now: Instant, id: u32, body: &[u8]) {
        let handled = match id {
            from_car::VERSION => self.version(now, body),
            _ if !self.live.matched => Ok(()),
            from_car::DEVICE => self.device(now, body),
            from_car::STATISTICS => self.tell_device(now),
            from_car::CHALLENGE => self.challenge(now, body),
            from_car::VERDICT => self.verdict(now, body),
            from_car::AUTHENTICATED => self.ask_features(now),
            from_car::FEATURES => self.features(now, body),
            from_car::PUBLIC_KEY => self.public_key(now, body),
            from_car::KEY_RECEIVED => self.key_received(now),
            from_car::MODULE => self.module(now, body),
            from_car::ENCODER => self.encoder(now, body),
            from_car::START => self.resume(now),
            from_car::PAUSE => self.pause(),
            from_car::RESET => self.reset(),
            from_car::FRAME_RATE => self.frame_rate(now, body),
            _ => Ok(()),
        };
        if let Err(reason) = handled {
            self.end(reason);
        }
    }

    /// 车机给出协议的版本。版本不受支持时答复不相符，然后告别。
    fn version(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        let version = Version::parse(body).map_err(|_| BROKEN)?;
        if self.live.matched {
            return Err(BROKEN);
        }
        let supported = Profile::of(version.major).is_some();
        let answer = Matched(supported).encode();
        self.send(now, Channel::Command, phone::MATCH, answer);
        if !supported {
            self.part(now);
            return Ok(());
        }
        self.live.car.version = Some(version);
        self.live.matched = true;
        self.live.beat = Some(now + BEAT);
        self.ask_features(now)
    }

    /// 询问车机的各项功能，并附上手机一侧的几项。
    fn ask_features(&mut self, now: Instant) -> Result<(), EndReason> {
        let kind = i32::try_from(self.settings.medium.kind()).unwrap_or_default();
        let own = [
            (Feature::AAC, 0),
            (Feature::ENCRYPTION, 0),
            (Feature::CONNECTION, kind),
        ];
        let own = own.map(|(name, value)| Feature { name, value });
        let body = Feature::encode_list(&own);
        self.send(now, Channel::Command, phone::FEATURES_WANTED, body);
        Ok(())
    }

    fn device(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        self.live.car.device = Some(Device::parse(body).map_err(|_| BROKEN)?);
        self.tell_device(now)
    }

    /// 把手机的设备信息交给车机，一次连接之内只交一次。
    fn tell_device(&mut self, now: Instant) -> Result<(), EndReason> {
        if !self.live.told {
            self.live.told = true;
            let body = self.settings.phone.encode();
            self.send(now, Channel::Command, phone::DEVICE, body);
        }
        Ok(())
    }

    fn challenge(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        let challenge = message::text(body).map_err(|_| BROKEN)?;
        let phone = &self.settings.phone;
        let answer = auth::answer(&phone.brand, &phone.model, &phone.sdk, challenge)
            .map_err(|_| EndReason::AuthenticationFailed)?;
        let body = message::with_text(&answer);
        self.send(now, Channel::Command, phone::ANSWER, body);
        Ok(())
    }

    fn verdict(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        if !message::flag(body).map_err(|_| BROKEN)? {
            return Err(EndReason::AuthenticationFailed);
        }
        let body = message::with_flag(true);
        self.send(now, Channel::Command, phone::VERDICT_SEEN, body);
        Ok(())
    }

    /// 车机给出它的各项功能。其中要求内容加密时，向它索取公钥，一次连接之内只索取一次。
    fn features(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        let mut features = self.live.car.features;
        Feature::parse_list(body, |feature| features.note(feature)).map_err(|_| BROKEN)?;
        features.listed = true;
        self.live.car.features = features;
        if features.encryption && matches!(self.live.secrecy, Secrecy::Clear) {
            self.live.secrecy = Secrecy::Asked;
            self.send(
                now,
                Channel::Command,
                phone::PUBLIC_KEY_WANTED,
                Bytes::new(),
            );
        }
        self.reconsider(now);
        Ok(())
    }

    /// 车机给出公钥：生成内容加密的密钥，以该公钥加密之后交给车机。此后发出的正文加密。
    fn public_key(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        if !matches!(self.live.secrecy, Secrecy::Asked) {
            return Err(BROKEN);
        }
        let public = message::text(body).map_err(|_| BROKEN)?;
        let (key, sealed) =
            key::exchange(public, &mut self.entropy).map_err(|_| EndReason::NegotiationFailed)?;
        let body = message::with_text(&sealed);
        self.send(now, Channel::Command, phone::KEY, body);
        self.live.secrecy = Secrecy::Sealing(Cipher::new(&key));
        Ok(())
    }

    /// 车机确认收到密钥：此后它发来的正文同样加密。
    fn key_received(&mut self, now: Instant) -> Result<(), EndReason> {
        match core::mem::replace(&mut self.live.secrecy, Secrecy::Clear) {
            Secrecy::Sealing(cipher) => {
                self.live.secrecy = Secrecy::Sealed(cipher);
                self.send(now, Channel::Command, phone::CIPHER_READY, Bytes::new());
                Ok(())
            }
            _ => Err(BROKEN),
        }
    }

    /// 车机告知某个模块的状态。麦克风一项影响车机可接收的内容；音乐一项是车机失去或重新取得声音的焦点时
    /// 对手机的要求：停止或继续播放媒体的声音。
    fn module(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        let module = Module::parse(body).map_err(|_| BROKEN)?;
        match (module.module, module.status) {
            (Module::MICROPHONE, status) => {
                let status = i32::try_from(status).unwrap_or(i32::MAX);
                self.live.car.features.microphone = Some(status);
                self.reconsider(now);
            }
            (Module::MUSIC, Module::IDLE) => self.media_output(false),
            (Module::MUSIC, Module::RUNNING) => self.media_output(true),
            _ => {}
        }
        Ok(())
    }

    /// 车机报告显示区域的大小。能力因此有变时向上层报告，等待新的计划；能力不变时按现有的计划答复。
    fn encoder(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        let screen = Encoder::parse(body).map_err(|_| BROKEN)?;
        if !car::sized(&screen) {
            return Err(BROKEN);
        }
        self.live.car.screen = Some(screen);
        self.live.view = None;
        self.release_held();
        let unchanged = self.live.offered == self.live.car.basis();
        self.reconsider(now);
        if unchanged {
            self.ready(now);
        }
        Ok(())
    }

    /// 车机要求改变每秒的帧数。画面由内容源编码，此处无从改变；如实答复，使车机不再等待。
    fn frame_rate(&mut self, now: Instant, body: &[u8]) -> Result<(), EndReason> {
        let wanted = FrameRate::parse(body).map_err(|_| BROKEN)?;
        self.send(
            now,
            Channel::Command,
            phone::FRAME_RATE_SET,
            wanted.encode(),
        );
        Ok(())
    }

    /// 对车机的了解有变：显示区域的大小已知时，向上层报告能力。功能表尚未到达而从未报告过时，
    /// 至多等待 [`FEATURES_WITHIN`]。
    fn reconsider(&mut self, now: Instant) {
        if self.live.car.basis().is_none() {
            return;
        }
        if self.live.car.features.listed || self.live.offered.is_some() {
            self.offer();
        } else if self.live.offer_by.is_none() {
            self.live.offer_by = Some(now + FEATURES_WITHIN);
        }
    }

    /// 按对车机的了解向上层报告能力；与上一次报告的相同时不再报告。
    pub(super) fn offer(&mut self) {
        self.live.offer_by = None;
        let basis = self.live.car.basis();
        if let Some(basis) = basis.filter(|basis| self.live.offered != Some(*basis)) {
            self.live.offered = Some(basis);
            let offer = basis.offer(self.settings.max_frame_rate);
            self.report(SinkNotice::Offer(offer));
        }
    }

    /// 计划已下达、车机已报告显示区域，而画面的大小尚未告知车机时，告知它。
    fn ready(&mut self, now: Instant) {
        let video = self.live.plan.as_ref().and_then(|plan| plan.video);
        let (Some(video), Some(_), None) = (video, self.live.car.screen, self.live.view) else {
            return;
        };
        let told = Encoder {
            width: u32::from(video.size.width),
            height: u32::from(video.size.height),
            frame_rate: u32::from(video.frame_rate),
        };
        self.send(now, Channel::Command, phone::ENCODER_READY, told.encode());
        self.live.view = Some(video.size);
    }

    /// 按计划开始，或在投屏期间按新的计划继续。没有向上层报告过能力时，计划无从执行，不予理会。
    ///
    /// 投屏期间再次被要求时，只有计划中有变化的部分重新开始：
    ///
    /// - 画面有变化：尚未有画面交给车机时，把新的大小告知车机；已有画面交给车机时，车机在本次连接之内
    ///   无法改用新的参数集，本次投屏到此结束；
    /// - 某一路声音的格式有变化：该路停止，待内容源按新的格式重新开始；
    /// - 麦克风不在新的计划之内：要求车机停止录音。
    pub(super) fn start(&mut self, now: Instant, plan: Plan) {
        if self.live.offered.is_none() {
            return;
        }
        if let Some(before) = self.live.plan.replace(plan.clone()) {
            if before.video != plan.video {
                if self.live.picture.given() {
                    return self.end(BROKEN);
                }
                self.live.view = None;
                self.release_held();
                self.live.picture.forget();
            }
            self.hush(now, |lane| before.audio.get(lane) != plan.audio.get(lane));
            if plan.microphone.is_empty() {
                self.stop_recording(now);
            }
        }
        // 没有投屏时的回馈由会话丢弃：车机此前要求停止播放媒体的声音时，随计划再报告一次。
        if self.live.media_refused && plan.audio.media.is_some() {
            self.feedback(Feedback::AudioOutput {
                lane: Lane::Media,
                available: false,
            });
        }
        self.ready(now);
    }

    /// 会话下达一项内容。
    pub(super) fn content(&mut self, now: Instant, content: Content) {
        match content {
            Content::VideoConfig(VideoConfig { parameter_sets, .. }) => {
                self.configure(parameter_sets)
            }
            Content::Video(frame) => {
                self.queue(frame);
                self.serve(now);
            }
            Content::AudioStart { lane, format } => self.sound_start(now, lane, format),
            Content::Audio(frame) => self.sound(now, frame),
            Content::AudioStop { lane } => self.sound_stop(now, lane),
            Content::MicrophoneOpen { format } => self.record(now, format),
            Content::MicrophoneClose => self.stop_recording(now),
            Content::Duck(_) => {}
        }
    }
}
