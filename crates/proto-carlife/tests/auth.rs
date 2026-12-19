//! 认证的应答：对照另一份实现算出的摘要。

use proto_carlife::auth::{answer, Unanswerable};

#[test]
fn the_answer_is_the_digest_of_the_device_and_the_challenge() {
    // 各段相连为 `CARLIFEOpenXPlayRelay1abc123`。
    assert_eq!(
        answer("OpenXPlay", "Relay", "1", "2.0;abc123").as_deref(),
        Ok("44c80685d945e049dcade5b1383b47a0")
    );
    // 各段相连为 `CARLIFEExampleRelay30q1w2e3`。
    assert_eq!(
        answer("Example", "Relay", "30", "2.0;q1w2e3").as_deref(),
        Ok("11d632650765676ee192bd4d241b0917")
    );
}

#[test]
fn the_answer_is_thirty_two_lower_case_hexadecimal_digits() {
    let text = answer("", "", "", "2.0;x").expect("挑战可以应答");
    assert_eq!(text.len(), 32);
    assert!(text
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
}

#[test]
fn every_part_of_the_device_changes_the_answer() {
    let base = answer("brand", "model", "30", "2.0;abc");
    assert_ne!(answer("other", "model", "30", "2.0;abc"), base);
    assert_ne!(answer("brand", "other", "30", "2.0;abc"), base);
    assert_ne!(answer("brand", "model", "31", "2.0;abc"), base);
    assert_ne!(answer("brand", "model", "30", "2.0;abd"), base);
}

#[test]
fn a_challenge_of_another_kind_or_with_nothing_chosen_is_not_answered() {
    for challenge in ["", "2.0;", "1.0;abc", "2.0", "abc", " 2.0;abc", "3.0;abc"] {
        assert_eq!(
            answer("brand", "model", "30", challenge),
            Err(Unanswerable),
            "{challenge:?}"
        );
    }
}
