//! 仿真中的无线网络。

use std::collections::VecDeque;
use std::net::Ipv4Addr;
use std::time::Duration;

use box_types::station::{Notice, Request, Station};
use box_types::{Input, InputOf, Instant, Job, Machine, Nothing, Output, OutputOf};

/// 仿真中可以加入的一个热点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hotspot {
    pub ssid: String,
    /// 开放的热点没有密码。
    pub password: Option<String>,
    /// 该网络的网关。
    pub gateway: Option<Ipv4Addr>,
    /// 加入之后经过该时长即不再可用。`None` 表示一直可用。
    pub lasts: Option<Duration>,
}

/// 无线网络的客户端一侧，在仿真中替代操作系统的无线网络服务：上方是无线网络客户端的边界，下方不需要任何边界。
///
/// 它知道若干个热点。要求加入的热点名称与密码均相符时报告已加入，否则报告未能加入；结果交给运行环境计算，
/// 经过一段时间才有。热点设有期限时，加入之后到期即报告不再可用。
///
/// 仿真中的网络并不因此而通断：各节点始终可以互相连接，此处只给出加入的结果。
pub struct Hotspots {
    known: Vec<Hotspot>,
    outputs: VecDeque<OutputOf<Hotspots>>,
    /// 每一次加入或离开的要求加一，用于识别已被放弃的要求的结果。
    attempt: u32,
    /// 已加入的热点到该时刻不再可用。
    expires: Option<Instant>,
    joins: usize,
}

impl Hotspots {
    pub fn new(known: Vec<Hotspot>) -> Self {
        Hotspots {
            known,
            outputs: VecDeque::new(),
            attempt: 0,
            expires: None,
            joins: 0,
        }
    }

    /// 至今报告已加入的次数。
    pub fn joins(&self) -> usize {
        self.joins
    }
}

/// 一次加入的结果，由运行环境送回。
pub struct Outcome {
    attempt: u32,
    /// 相符的热点：网关与期限。没有相符的热点时为 `None`。
    found: Option<(Option<Ipv4Addr>, Option<Duration>)>,
}

impl Job for Outcome {
    type Done = Outcome;

    fn run(self) -> Outcome {
        self
    }
}

impl Machine for Hotspots {
    type Down = Nothing;
    type Up = Station;
    type Job = Outcome;

    fn handle(&mut self, now: Instant, input: InputOf<Self>) {
        match input {
            Input::Above(request) => {
                // 此前加入的或正在加入的热点先行放弃。
                self.attempt = self.attempt.wrapping_add(1);
                self.expires = None;
                if let Request::Join { ssid, password } = request {
                    let matches =
                        |known: &&Hotspot| known.ssid == ssid && known.password == password;
                    let found = self.known.iter().find(matches);
                    let outcome = Outcome {
                        attempt: self.attempt,
                        found: found.map(|found| (found.gateway, found.lasts)),
                    };
                    self.outputs.push_back(Output::Job(outcome));
                }
            }
            Input::Done(outcome) if outcome.attempt == self.attempt => {
                let notice = match outcome.found {
                    Some((gateway, lasts)) => {
                        self.joins += 1;
                        self.expires = lasts.map(|lasts| now + lasts);
                        Notice::Joined { gateway }
                    }
                    None => Notice::Failed,
                };
                self.outputs.push_back(Output::Above(notice));
            }
            // 已被放弃的要求的结果。
            Input::Done(_) => {}
            Input::Tick => {
                if self.expires.take_if(|at| *at <= now).is_some() {
                    self.outputs.push_back(Output::Above(Notice::Lost));
                }
            }
            Input::Below(never) => match never {},
        }
    }

    fn poll_output(&mut self, _now: Instant) -> Option<OutputOf<Self>> {
        self.outputs.pop_front()
    }

    fn next_wake(&self) -> Option<Instant> {
        self.expires
    }
}

#[cfg(test)]
mod tests {
    use box_types::Strict;

    use super::*;

    const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 43, 1);

    fn at(seconds: u64) -> Instant {
        Instant::from_origin(Duration::from_secs(seconds))
    }

    /// 知道两个热点的一台：有密码、一直可用的 `Car`，以及开放、加入 10 秒之后不再可用的 `Cafe`。
    fn fresh() -> Strict<Hotspots> {
        let car = Hotspot {
            ssid: "Car".to_string(),
            password: Some("car-secret-1".to_string()),
            gateway: Some(GATEWAY),
            lasts: None,
        };
        let cafe = Hotspot {
            ssid: "Cafe".to_string(),
            password: None,
            gateway: None,
            lasts: Some(Duration::from_secs(10)),
        };
        let mut hotspots = Strict::new(Hotspots::new(vec![car, cafe]));
        assert!(hotspots.poll_output(at(0)).is_none());
        hotspots
    }

    fn join(ssid: &str, password: Option<&str>) -> InputOf<Hotspots> {
        Input::Above(Request::Join {
            ssid: ssid.to_string(),
            password: password.map(str::to_string),
        })
    }

    /// 交付一项输入，给出随之交出的计算与报告的事：各至多一项。
    fn fed(
        hotspots: &mut Strict<Hotspots>,
        now: Instant,
        input: InputOf<Hotspots>,
    ) -> (Option<Outcome>, Option<Notice>) {
        hotspots.handle(now, input);
        let outcome = match hotspots.poll_output(now) {
            Some(Output::Job(job)) => (Some(job), None),
            Some(Output::Above(notice)) => (None, Some(notice)),
            None => (None, None),
        };
        assert!(hotspots.poll_output(now).is_none());
        outcome
    }

    /// 要求加入一个热点，给出随之交出的计算。
    fn asked(
        hotspots: &mut Strict<Hotspots>,
        now: Instant,
        ssid: &str,
        password: Option<&str>,
    ) -> Outcome {
        let (job, notice) = fed(hotspots, now, join(ssid, password));
        assert_eq!(notice, None);
        job.expect("加入的结果交给运行环境计算")
    }

    /// 送回一项计算的结果，给出随之报告的事。
    fn answered(hotspots: &mut Strict<Hotspots>, now: Instant, outcome: Outcome) -> Option<Notice> {
        let (job, notice) = fed(hotspots, now, Input::Done(outcome.run()));
        assert!(job.is_none());
        notice
    }

    /// 到 `now` 时报告的事。
    fn ticked(hotspots: &mut Strict<Hotspots>, now: Instant) -> Option<Notice> {
        let (job, notice) = fed(hotspots, now, Input::Tick);
        assert!(job.is_none());
        notice
    }

    #[test]
    fn a_hotspot_is_joined_only_with_its_name_and_its_password() {
        let mut hotspots = fresh();

        let job = asked(&mut hotspots, at(0), "Car", Some("car-secret-1"));
        let joined = Notice::Joined {
            gateway: Some(GATEWAY),
        };
        assert_eq!(answered(&mut hotspots, at(1), job), Some(joined));
        assert_eq!((hotspots.inner().joins(), hotspots.next_wake()), (1, None));

        for (ssid, password) in [
            ("Car", Some("wrong")),
            ("Car", None),
            ("Cafe", Some("car-secret-1")),
            ("Elsewhere", None),
        ] {
            let job = asked(&mut hotspots, at(2), ssid, password);
            let failed = answered(&mut hotspots, at(2), job);
            assert_eq!(failed, Some(Notice::Failed), "{ssid}");
        }
        assert_eq!(hotspots.inner().joins(), 1);
    }

    #[test]
    fn a_hotspot_with_a_term_is_lost_when_the_term_is_up() {
        let mut hotspots = fresh();
        let job = asked(&mut hotspots, at(0), "Cafe", None);
        let joined = Notice::Joined { gateway: None };
        assert_eq!(answered(&mut hotspots, at(2), job), Some(joined));

        // 期限自加入时起算。
        assert_eq!(hotspots.next_wake(), Some(at(12)));
        assert_eq!(ticked(&mut hotspots, at(11)), None);
        assert_eq!(ticked(&mut hotspots, at(12)), Some(Notice::Lost));
        // 只报告一次。
        assert_eq!(hotspots.next_wake(), None);
        assert_eq!(ticked(&mut hotspots, at(30)), None);
    }

    #[test]
    fn a_request_given_up_reports_nothing_afterwards() {
        // 正在加入时改为加入另一个热点：只报告后一个的结果。
        let mut hotspots = fresh();
        let first = asked(&mut hotspots, at(0), "Cafe", None);
        let second = asked(&mut hotspots, at(0), "Car", Some("car-secret-1"));
        assert_eq!(answered(&mut hotspots, at(1), first), None);
        let joined = Notice::Joined {
            gateway: Some(GATEWAY),
        };
        assert_eq!(answered(&mut hotspots, at(1), second), Some(joined));
        assert_eq!(hotspots.inner().joins(), 1);

        // 正在加入时离开：不报告结果。
        let leave = || Input::Above(Request::Leave);
        let mut hotspots = fresh();
        let job = asked(&mut hotspots, at(0), "Cafe", None);
        assert!(matches!(fed(&mut hotspots, at(0), leave()), (None, None)));
        assert_eq!(answered(&mut hotspots, at(1), job), None);

        // 加入之后离开：到期时不再报告。
        let mut hotspots = fresh();
        let job = asked(&mut hotspots, at(0), "Cafe", None);
        assert!(answered(&mut hotspots, at(1), job).is_some());
        assert!(matches!(fed(&mut hotspots, at(2), leave()), (None, None)));
        assert_eq!(hotspots.next_wake(), None);
        assert_eq!(ticked(&mut hotspots, at(30)), None);
    }
}
