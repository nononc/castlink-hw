//! 仿真中的配件身份。

use std::collections::VecDeque;

use box_types::identity::{Identity, Notice, Request};
use box_types::{Input, InputOf, Instant, Job, Machine, Nothing, Output, OutputOf};
use bytes::Bytes;

/// 配件身份，在仿真中替代认证芯片或远程签名服务：上方是配件身份的边界，下方不需要任何边界。
///
/// 证书是 [`Signer::CERTIFICATE`]，签名即为挑战本身。每项要求都交给运行环境计算，经过一段时间才有答复；
/// 以 [`Signer::unavailable`] 构造时，每项要求的答复都是无法完成。
pub struct Signer {
    outputs: VecDeque<OutputOf<Signer>>,
    available: bool,
}

impl Signer {
    /// 它给出的证书。
    pub const CERTIFICATE: [u8; 4] = [0xDE, 0xAD, 0xBE, 0xEF];

    pub fn new() -> Self {
        Signer {
            outputs: VecDeque::new(),
            available: true,
        }
    }

    /// 无法给出任何内容的身份。
    pub fn unavailable() -> Self {
        Signer {
            outputs: VecDeque::new(),
            available: false,
        }
    }
}

impl Default for Signer {
    fn default() -> Self {
        Signer::new()
    }
}

/// 一项要求的答复，由运行环境送回。
pub struct Answer(Notice);

impl Job for Answer {
    type Done = Notice;

    fn run(self) -> Notice {
        self.0
    }
}

impl Machine for Signer {
    type Down = Nothing;
    type Up = Identity;
    type Job = Answer;

    fn handle(&mut self, _now: Instant, input: InputOf<Self>) {
        let output = match input {
            Input::Above(_) if !self.available => Output::Job(Answer(Notice::Unavailable)),
            Input::Above(Request::Certificate) => {
                let certificate = Bytes::from_static(&Signer::CERTIFICATE);
                Output::Job(Answer(Notice::Certificate(certificate)))
            }
            Input::Above(Request::Sign { challenge }) => {
                Output::Job(Answer(Notice::Signature(challenge)))
            }
            Input::Done(notice) => Output::Above(notice),
            Input::Below(never) => match never {},
            Input::Tick => return,
        };
        self.outputs.push_back(output);
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use box_types::Strict;

    use super::*;

    /// 向 `signer` 提出一项要求，执行它交出的计算并送回，给出它的答复。
    fn answer(signer: &mut Strict<Signer>, request: Request) -> Notice {
        let now = Instant::ORIGIN;
        signer.handle(now, Input::Above(request));
        let Some(Output::Job(job)) = signer.poll_output(now) else {
            panic!("每项要求都应当交给运行环境计算");
        };
        assert!(signer.poll_output(now).is_none());
        signer.handle(now, Input::Done(job.run()));
        let Some(Output::Above(notice)) = signer.poll_output(now) else {
            panic!("计算送回之后应当答复");
        };
        assert!(signer.poll_output(now).is_none());
        notice
    }

    #[test]
    fn the_certificate_is_the_fixed_one_and_the_signature_is_the_challenge_itself() {
        let mut signer = Strict::new(Signer::default());
        assert!(signer.poll_output(Instant::ORIGIN).is_none());

        let certificate = Bytes::from_static(&Signer::CERTIFICATE);
        assert_eq!(
            answer(&mut signer, Request::Certificate),
            Notice::Certificate(certificate)
        );
        let challenge = Bytes::from_static(&[1, 2, 3]);
        let request = Request::Sign {
            challenge: challenge.clone(),
        };
        assert_eq!(answer(&mut signer, request), Notice::Signature(challenge));
        // 时间的流逝不引起任何动作。
        signer.handle(Instant::ORIGIN, Input::Tick);
        assert!(signer.poll_output(Instant::ORIGIN).is_none());
    }

    #[test]
    fn an_identity_that_is_unavailable_answers_every_request_with_that() {
        let mut signer = Strict::new(Signer::unavailable());
        assert!(signer.poll_output(Instant::ORIGIN).is_none());

        let sign = Request::Sign {
            challenge: Bytes::from_static(&[9]),
        };
        for request in [Request::Certificate, sign] {
            assert_eq!(answer(&mut signer, request), Notice::Unavailable);
        }
    }
}
