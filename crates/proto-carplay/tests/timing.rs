//! 时间同步：询问与应答的字节与另行计算的值逐字节对照，按应答校正时钟，以及不予采用的应答。
//!
//! 对照值不是由此处的实现生成的，与 CastLink 的用例出自同一批。

mod support;

use core::time::Duration;
use support::hex;

use box_sim::Rng;
use box_types::Instant;
use proto_carplay::timing::{Clock, Stamp, INTERVAL, LENGTH};

/// 对照值中的起点：1900 年起 4005468800.5 秒。
const ORIGIN: Stamp = Stamp(0xEEBE_9A80_8000_0000);
const SECOND: u64 = 1 << 32;
/// 对照值中手机的应答：收到与发出的时刻均在起点之后 0.26 秒。
const ANSWER: &str = "80d3000700000000eebe9a8080000000eebe9a80c28f6000eebe9a80c28f6000";

fn at(millis: u64) -> Instant {
    Instant::from_origin(Duration::from_secs(100) + Duration::from_millis(millis))
}

fn clock() -> Clock {
    Clock::new(ORIGIN, at(0))
}

/// 时钟在 `now` 给出的时刻与询问时填写的时刻 `sent` 之差。询问发出于 `at(0)`。
fn adjusted_from(clock: &Clock, sent: u64, now: Instant) -> u64 {
    clock.now(now).0.wrapping_sub(sent)
}

/// 配件的时钟比「起点加上已经过的时间」快的量。
fn adjusted(clock: &Clock, millis: u64) -> i64 {
    let unadjusted = ORIGIN
        .0
        .wrapping_add(Stamp::after(Duration::from_millis(millis)).0);
    clock.now(at(millis)).0.wrapping_sub(unadjusted) as i64
}

#[test]
fn a_moment_is_written_as_seconds_and_a_binary_fraction() {
    assert_eq!(LENGTH, 32);
    assert_eq!(INTERVAL, Duration::from_secs(1));
    assert_eq!(
        Stamp::after(Duration::from_millis(4_005_468_800_500)),
        ORIGIN
    );
    assert_eq!(Stamp::after(Duration::ZERO), Stamp(0));
    assert_eq!(Stamp::after(Duration::from_secs(1)), Stamp(SECOND));
    assert_eq!(Stamp::after(Duration::from_millis(250)), Stamp(SECOND / 4));
    // 1970 年在 1900 年之后 2 208 988 800 秒。
    assert_eq!(Stamp::unix(Duration::ZERO), Stamp(2_208_988_800 * SECOND));
    assert_eq!(
        Stamp::unix(Duration::from_millis(1_500)),
        Stamp(2_208_988_801 * SECOND + SECOND / 2)
    );
    assert_eq!(Stamp::after(Duration::from_millis(20)), Stamp(0x051E_B851));
    assert_eq!(
        Stamp::after(Duration::from_nanos(999_999_999)),
        Stamp(0xFFFF_FFFB)
    );
    // 秒数超出 32 位时从零重新计数。
    assert_eq!(
        Stamp::after(Duration::from_secs((1 << 32) + 5)),
        Stamp(5 * SECOND)
    );
}

#[test]
fn the_clock_starts_at_its_origin_and_runs_with_time() {
    let clock = clock();

    assert_eq!(clock.now(at(0)), ORIGIN);
    assert_eq!(clock.now(at(1000)), Stamp(ORIGIN.0 + SECOND));
    assert_eq!(clock.now(at(1500)), Stamp(ORIGIN.0 + SECOND + SECOND / 2));
}

#[test]
fn the_question_sent_to_the_phone_is_the_one_computed_elsewhere() {
    let mut clock = clock();

    assert_eq!(
        clock.ask(at(0)).to_vec(),
        hex("80d200070000000000000000000000000000000000000000eebe9a8080000000")
    );
    assert_eq!(
        clock.ask(at(1000)).to_vec(),
        hex("80d200070000000000000000000000000000000000000000eebe9a8180000000")
    );
}

#[test]
fn an_answer_moves_the_clock_onto_the_phone_s() {
    let mut clock = clock();
    clock.ask(at(0));

    // 往返共 20 毫秒，手机的时钟快四分之一秒。
    assert_eq!(clock.receive(at(20), &hex(ANSWER)), None);

    assert_eq!(adjusted(&clock, 20), 0x4000_03D7);
    assert!((adjusted(&clock, 5000) - (SECOND / 4) as i64).abs() < (SECOND / 1000) as i64);
}

#[test]
fn a_clock_that_is_ahead_of_the_phone_s_is_moved_back() {
    let mut clock = clock();
    clock.ask(at(0));
    let mut behind = hex(ANSWER);
    // 手机收到与发出的时刻均在起点之前 0.25 秒。
    behind[16..24].copy_from_slice(&0xEEBE_9A80_4000_0000u64.to_be_bytes());
    behind[24..32].copy_from_slice(&0xEEBE_9A80_4000_0000u64.to_be_bytes());

    assert_eq!(clock.receive(at(0), &behind), None);

    assert_eq!(adjusted(&clock, 0), -((SECOND / 4) as i64));
}

#[test]
fn a_later_answer_adds_to_what_was_adjusted_before() {
    let mut clock = clock();
    clock.ask(at(0));
    clock.receive(at(20), &hex(ANSWER));

    // 再次询问，手机的时钟与校正之后的时钟已经一致：不再校正。
    let question = clock.ask(at(1000));
    let moment = &question[24..];
    let agreeing = [&hex("80d3000700000000"), moment, moment, moment].concat();
    clock.receive(at(1000), &agreeing);
    assert_eq!(adjusted(&clock, 1000), 0x4000_03D7);

    // 又一次询问，手机的时钟又快了四分之一秒：在原有的校正量上累加。
    let question = clock.ask(at(2000));
    let moment = u64::from_be_bytes(question[24..].try_into().expect("8 字节"));
    let ahead = (moment + SECOND / 4).to_be_bytes();
    let answer = [&hex("80d3000700000000"), &question[24..], &ahead, &ahead].concat();
    clock.receive(at(2000), &answer);
    assert_eq!(adjusted(&clock, 2000), 0x4000_03D7 + (SECOND / 4) as i64);
}

#[test]
fn an_answer_is_used_once() {
    let mut clock = clock();
    clock.ask(at(0));
    clock.receive(at(20), &hex(ANSWER));

    clock.receive(at(40), &hex(ANSWER));

    assert_eq!(adjusted(&clock, 40), 0x4000_03D7);
}

#[test]
fn an_answer_to_another_question_is_ignored_and_the_right_one_still_counts() {
    let mut clock = clock();
    let mut other = hex(ANSWER);
    other[15] ^= 0x01;

    // 尚未询问过。
    clock.receive(at(0), &hex(ANSWER));
    assert_eq!(adjusted(&clock, 0), 0);

    clock.ask(at(0));
    clock.receive(at(10), &other);
    assert_eq!(adjusted(&clock, 10), 0);

    clock.receive(at(20), &hex(ANSWER));
    assert_eq!(adjusted(&clock, 20), 0x4000_03D7);
}

#[test]
fn an_answer_that_took_a_second_or_more_or_less_than_no_time_is_not_used() {
    for (millis, used) in [(999, true), (1000, false), (1200, false)] {
        let mut clock = clock();
        clock.ask(at(0));
        clock.receive(at(millis), &hex(ANSWER));
        assert_eq!(adjusted(&clock, millis) != 0, used, "{millis} 毫秒");
    }

    // 手机声称处理耗时半秒，而往返总共只有 20 毫秒。
    let mut clock = clock();
    clock.ask(at(0));
    let mut impossible = hex(ANSWER);
    impossible[24..32].copy_from_slice(&0xEEBE_9A81_428F_6000u64.to_be_bytes());
    clock.receive(at(20), &impossible);
    assert_eq!(adjusted(&clock, 20), 0);

    // 不予采用的应答同样视为已应答：相同的应答再次到达时仍不采用。
    clock.receive(at(20), &hex(ANSWER));
    assert_eq!(adjusted(&clock, 20), 0);
}

#[test]
fn a_phone_whose_clock_is_decades_away_is_followed_all_the_same() {
    // 转接盒没有带电池的时钟，上电时的时刻可以与手机相差数十年。
    let years = |count: u64| count * 365 * 24 * 3600 * SECOND;
    for (there, expected) in [
        (ORIGIN.0.wrapping_add(years(56)), years(56) as i64),
        (ORIGIN.0.wrapping_sub(years(56)), -(years(56) as i64)),
    ] {
        let mut clock = clock();
        let question = clock.ask(at(0));
        let moment = there.to_be_bytes();
        let answer = [&hex("80d3000700000000"), &question[24..], &moment, &moment].concat();

        assert_eq!(clock.receive(at(0), &answer), None);

        assert_eq!(adjusted(&clock, 0), expected);
    }
}

#[test]
fn moments_no_round_trip_can_be_computed_from_leave_the_clock_as_it_was() {
    // 手机声称自收到至发出相隔半个计数范围：往返的时长超出可表示的范围。
    for received_there in [0, 1, ORIGIN.0, 1 << 63, u64::MAX] {
        let sent_there = received_there.wrapping_add(1 << 63);
        for origin in [ORIGIN, Stamp(0), Stamp(u64::MAX), Stamp(1 << 63)] {
            let mut clock = Clock::new(origin, at(0));
            let question = clock.ask(at(0));
            let before = clock.now(at(20));
            let answer = [
                &hex("80d3000700000000")[..],
                &question[24..],
                &received_there.to_be_bytes(),
                &sent_there.to_be_bytes(),
            ]
            .concat();

            assert_eq!(clock.receive(at(20), &answer), None);

            assert_eq!(clock.now(at(20)), before, "{received_there:#x}");
        }
    }
}

#[test]
fn whatever_moments_an_answer_carries_it_is_used_once_or_not_at_all_and_nothing_fails() {
    let mut rng = Rng::new(11);
    let mut used = 0;
    for round in 0..50_000 {
        let mut clock = Clock::new(Stamp(rng.next_u64()), at(0));
        let question = clock.ask(at(0));
        let sent = u64::from_be_bytes(question[24..].try_into().expect("8 字节"));
        // 手机填写的两个时刻：一部分与询问的时刻相近，其余任意。
        let near = |rng: &mut Rng| {
            sent.wrapping_add(rng.below(4 * SECOND))
                .wrapping_sub(2 * SECOND)
        };
        let (received_there, sent_there) = match round % 3 {
            0 => (near(&mut rng), near(&mut rng)),
            1 => (near(&mut rng), rng.next_u64()),
            _ => (rng.next_u64(), rng.next_u64()),
        };
        let answer = [
            &hex("80d3000700000000")[..],
            &question[24..],
            &received_there.to_be_bytes(),
            &sent_there.to_be_bytes(),
        ]
        .concat();
        let arrives = at(rng.below(1_500));
        let before = adjusted_from(&clock, sent, arrives);

        assert_eq!(clock.receive(arrives, &answer), None);

        let after = adjusted_from(&clock, sent, arrives);
        used += u32::from(after != before);
        // 同一份应答再次到达时不再采用。
        assert_eq!(clock.receive(arrives, &answer), None);
        assert_eq!(adjusted_from(&clock, sent, arrives), after);
    }
    // 两种结果均出现过。
    assert!((1_000..49_000).contains(&used), "{used}");
}

#[test]
fn asking_again_forgets_the_earlier_question() {
    let mut clock = clock();
    clock.ask(at(0));
    clock.ask(at(1000));

    clock.receive(at(1020), &hex(ANSWER));

    assert_eq!(adjusted(&clock, 1020), 0);
}

#[test]
fn the_phone_s_question_is_answered_with_its_moment_and_the_accessory_s() {
    let mut clock = clock();
    let question = hex("80d200070000000000000000000000000000000000000000f001020304050607");

    let answer = clock.receive(at(1500), &question).expect("询问即有应答");

    assert_eq!(
        answer.to_vec(),
        hex("80d3000700000000f001020304050607eebe9a8200000000eebe9a8200000000")
    );

    // 校正之后的时钟应答的是校正之后的时刻。
    clock.ask(at(2000));
    let mut ahead = hex(ANSWER);
    ahead[8..16].copy_from_slice(&0xEEBE_9A82_8000_0000u64.to_be_bytes());
    ahead[16..24].copy_from_slice(&0xEEBE_9A83_8000_0000u64.to_be_bytes());
    ahead[24..32].copy_from_slice(&0xEEBE_9A83_8000_0000u64.to_be_bytes());
    clock.receive(at(2000), &ahead);
    let answer = clock.receive(at(2000), &question).expect("询问即有应答");
    assert_eq!(answer[16..24], 0xEEBE_9A83_8000_0000u64.to_be_bytes());
}

#[test]
fn what_is_not_a_timing_packet_is_ignored() {
    let mut clock = clock();
    clock.ask(at(0));
    let question = hex("80d200070000000000000000000000000000000000000000f001020304050607");

    let mut other_first_byte = question.clone();
    other_first_byte[0] = 0x81;
    let mut other_kind = hex(ANSWER);
    other_kind[1] = 212;
    for packet in [
        &question[..31],
        &[question.as_slice(), &[0]].concat(),
        &other_first_byte,
        &other_kind,
        &[],
    ] {
        assert_eq!(clock.receive(at(20), packet), None);
        assert_eq!(adjusted(&clock, 20), 0);
    }

    clock.receive(at(20), &hex(ANSWER));
    assert_eq!(adjusted(&clock, 20), 0x4000_03D7);
}
