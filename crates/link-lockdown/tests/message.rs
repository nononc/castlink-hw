//! 主机的请求：设备一侧只读出据以应答的各项。

mod support;

use link_lockdown::message::{Name, Request, MAX_NAME};
use link_lockdown::plist::Malformed;
use support::{document, request, string};

fn name(text: &str) -> Name<'_> {
    Name::new(text.as_bytes()).expect("是一个名称")
}

#[test]
fn requests_written_by_a_real_host_are_read() {
    assert_eq!(
        Request::parse(support::QUERY_TYPE.as_bytes()),
        Ok(Request {
            name: name("QueryType"),
            key: None,
            domain: false,
        })
    );
    assert_eq!(
        Request::parse(support::GET_PRODUCT_VERSION.as_bytes()),
        Ok(Request {
            name: name("GetValue"),
            key: Some(name("ProductVersion")),
            domain: false,
        })
    );
    assert_eq!(
        Request::parse(&support::pair()),
        Ok(Request {
            name: name("Pair"),
            key: None,
            domain: false,
        })
    );
}

#[test]
fn a_request_naming_a_domain_is_marked_so() {
    let body = request(
        "GetValue",
        &format!(
            "{}{}",
            string("Domain", "com.apple.mobile.battery"),
            string("Key", "BatteryCurrentCapacity")
        ),
    );

    assert_eq!(
        Request::parse(&body),
        Ok(Request {
            name: name("GetValue"),
            key: Some(name("BatteryCurrentCapacity")),
            domain: true,
        })
    );
    // 域不是文字时同样算作指明了域。
    let body = request("GetValue", "<key>Domain</key><true/>");
    assert!(Request::parse(&body).expect("可以读出").domain);
}

#[test]
fn an_item_given_twice_counts_as_given_last() {
    let body = document(&format!(
        "{}{}{}{}",
        string("Request", "Pair"),
        string("Key", "First"),
        string("Request", "QueryType"),
        string("Key", "Second"),
    ));

    assert_eq!(
        Request::parse(&body),
        Ok(Request {
            name: name("QueryType"),
            key: Some(name("Second")),
            domain: false,
        })
    );
}

#[test]
fn a_name_is_made_of_plain_letters_and_is_not_too_long() {
    for usable in [
        "a",
        "GetValue",
        "com.apple.mobile-lockdown_2",
        &"n".repeat(MAX_NAME),
    ] {
        assert_eq!(name(usable).as_str(), usable);
    }
    let long = "n".repeat(MAX_NAME + 1);
    for unusable in [
        "",
        " ",
        "Get Value",
        "a&amp;b",
        "a<b",
        "名称",
        "a\n",
        "a/b",
        &long,
    ] {
        assert_eq!(Name::new(unusable.as_bytes()), None, "{unusable:?}");
    }
    assert_eq!(Name::new(b"\xFF"), None);
}

#[test]
fn a_body_without_a_usable_name_is_refused() {
    let long = "n".repeat(MAX_NAME + 1);
    let bodies = [
        document(&string("Label", "usbmuxd")),
        document(""),
        document("<key>Request</key><true/>"),
        document("<key>Request</key><data>UGFpcg==</data>"),
        document("<key>Request</key><dict/>"),
        document(&string("Request", "")),
        document(&string("Request", "Get Value")),
        document(&string("Request", "Pair&amp;")),
        document(&string("Request", &long)),
        // 键须同样是一个名称。
        request("GetValue", &string("Key", "Product Version")),
        request("GetValue", "<key>Key</key><integer>1</integer>"),
        // 名称之后有无法读出的一项。
        document(&format!("{}<key>a</key>", string("Request", "Pair"))),
        b"bplist00".to_vec(),
        Vec::new(),
    ];
    for body in bodies {
        assert_eq!(
            Request::parse(&body),
            Err(Malformed),
            "{}",
            String::from_utf8_lossy(&body)
        );
    }
}
