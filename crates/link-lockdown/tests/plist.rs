//! XML 属性列表的读写：真实的主机写出的请求逐项读出，写出的文档可以读回，任意字节不使读取 panic。

mod support;

use box_sim::Rng;
use link_lockdown::plist::{data, entries, text, Malformed, Value, Writer, MAX_DEPTH};

/// 顶层字典中的各项；任何一项无法读出时为错误。
fn read(document: &[u8]) -> Result<Vec<(String, Value<'_>)>, Malformed> {
    let keyed = |entry: Result<(&[u8], _), _>| {
        entry.map(|(key, value)| (String::from_utf8_lossy(key).into_owned(), value))
    };
    entries(document)?.map(keyed).collect()
}

fn owned(key: &str, value: Value<'static>) -> (String, Value<'static>) {
    (key.to_string(), value)
}

#[test]
fn a_request_written_by_a_real_host_is_read_item_by_item() {
    assert_eq!(
        read(support::GET_PRODUCT_VERSION.as_bytes()),
        Ok(vec![
            owned("Label", Value::String(b"idevicepair")),
            owned("Key", Value::String(b"ProductVersion")),
            owned("Request", Value::String(b"GetValue")),
        ])
    );
}

#[test]
fn nested_dictionaries_and_arrays_are_passed_over_whole() {
    let pair = support::pair();

    let items = read(&pair).expect("可以读出");

    let keys: Vec<&str> = items.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "Label",
            "PairRecord",
            "Request",
            "ProtocolVersion",
            "PairingOptions"
        ]
    );
    assert_eq!(items[1].1, Value::Nested);
    assert_eq!(items[2].1, Value::String(b"Pair"));
    assert_eq!(items[4].1, Value::Nested);

    let listed = support::document(
        "<key>Names</key><array><string>a</string><array><dict/></array></array>\
         <key>After</key><true/>",
    );
    assert_eq!(
        read(&listed),
        Ok(vec![
            owned("Names", Value::Nested),
            owned("After", Value::Bool(true)),
        ])
    );
}

#[test]
fn each_kind_of_value_is_told_apart_and_given_as_written() {
    let document = support::document(
        "<key>s</key><string>a &amp; b</string>\
         <key>d</key><data>\n\tZm9v\n\t</data>\
         <key>i</key><integer>-7</integer>\
         <key>r</key><real>1.5</real>\
         <key>t</key><date>2001-01-01T00:00:00Z</date>\
         <key>yes</key><true/><key>no</key><false />\
         <key>blank</key><string></string>\
         <key>none</key><string/>\
         <key>nothing</key><data/>\
         <key>hollow</key><dict/>",
    );

    assert_eq!(
        read(&document),
        Ok(vec![
            owned("s", Value::String(b"a &amp; b")),
            owned("d", Value::Data(b"\n\tZm9v\n\t")),
            owned("i", Value::Integer(b"-7")),
            owned("r", Value::Real(b"1.5")),
            owned("t", Value::Date(b"2001-01-01T00:00:00Z")),
            owned("yes", Value::Bool(true)),
            owned("no", Value::Bool(false)),
            owned("blank", Value::String(b"")),
            owned("none", Value::String(b"")),
            owned("nothing", Value::Data(b"")),
            owned("hollow", Value::Nested),
        ])
    );
}

#[test]
fn declarations_comments_and_attributes_are_not_part_of_the_content() {
    let document = b"<?xml version=\"1.0\"?><!-- <dict> --><!DOCTYPE plist>\n\
        <plist version=\"1.0\" ><!-- a --><dict ><!-- b -->\
        <key>Request</key><!-- c --><string>QueryType</string></dict></plist>";

    assert_eq!(
        read(document),
        Ok(vec![owned("Request", Value::String(b"QueryType"))])
    );
    // 没有声明、字典为空的文档同样可以读出；字典结束之后的内容不被查看。
    assert_eq!(read(b"<plist><dict/></plist>"), Ok(vec![]));
    assert_eq!(read(b"<plist><dict></dict>whatever <<<"), Ok(vec![]));
}

#[test]
fn a_document_that_is_not_a_dictionary_in_a_property_list_is_refused() {
    for document in [
        &b""[..],
        b"   ",
        b"bplist00\x00\x01",
        b"<dict></dict>",
        b"<other><dict/></other>",
        b"<other><dict><key>a</key><true/></dict></other>",
        b"<plist><array></array></plist>",
        b"<plist><string>x</string></plist>",
        b"<plist>",
        b"<plist><dict>",
        b"<plist",
        b"<?xml",
        b"<!-- <plist><dict/></plist>",
        b"<!DOCTYPE plist [<!ENTITY a \"b\">]><plist><dict/></plist>",
        b"</plist>",
        b"text<plist><dict/></plist>",
    ] {
        assert_eq!(read(document), Err(Malformed), "{document:?}");
    }
}

#[test]
fn an_item_that_cannot_be_read_ends_the_reading_with_one_error() {
    for broken in [
        "<key>a</key>",
        "<key>a</key><string>x",
        "<key>a</key><string>x</data>",
        "<key>a</key><string><b>x</b></string>",
        "<key>a</key><string><![CDATA[x]]></string>",
        "<key>a</key><string>x<!-- c -->y</string>",
        "<key>a</key><unknown>x</unknown>",
        "<key>a</key><unknown/>",
        "<key>a</key><key>b</key>",
        "<key>a</key>text<true/>",
        "<key>a</key></dict>",
        "<key>a<true/></key><true/>",
        "<key/><true/>",
        "<string>x</string>",
        "<true/>",
        "text",
        "<key>a</key><array><string>",
        "<key>a</key><array><string>x</data></array>",
        "<key>a</key><dict></array>",
    ] {
        let document = support::document(&format!("<key>first</key><true/>{broken}"));
        let mut items = entries(&document).expect("开头可以读出");

        assert_eq!(items.next(), Some(Ok((&b"first"[..], Value::Bool(true)))));
        assert_eq!(items.next(), Some(Err(Malformed)), "{broken}");
        assert_eq!(items.next(), None, "{broken}");
    }
    // 输入在字典结束之前结束。
    let mut items = entries(b"<plist><dict><key>a</key><true/>").expect("开头可以读出");
    assert!(matches!(items.next(), Some(Ok(_))));
    assert_eq!(items.next(), Some(Err(Malformed)));
    assert_eq!(items.next(), None);
}

#[test]
fn nesting_is_followed_to_a_limit_and_no_further() {
    let nested = |depth: usize| {
        let inner = format!("{}{}", "<array>".repeat(depth), "</array>".repeat(depth));
        support::document(&format!("<key>a</key>{inner}<key>b</key><true/>"))
    };

    assert_eq!(
        read(&nested(MAX_DEPTH)),
        Ok(vec![
            owned("a", Value::Nested),
            owned("b", Value::Bool(true)),
        ])
    );
    assert_eq!(read(&nested(MAX_DEPTH + 1)), Err(Malformed));
}

#[test]
fn entities_in_text_are_restored() {
    assert_eq!(text(b"plain").as_deref(), Some("plain"));
    assert_eq!(text(b"").as_deref(), Some(""));
    assert_eq!(
        text(b"&lt;a&gt; &amp; &quot;b&quot; &apos;c&apos;").as_deref(),
        Some("<a> & \"b\" 'c'")
    );
    assert_eq!(text(b"&#65;&#x42;&#x4e2d;").as_deref(), Some("AB中"));
    assert_eq!(text("中文".as_bytes()).as_deref(), Some("中文"));
    for unusable in [
        &b"&"[..],
        b"&amp",
        b"&bogus;",
        b"&#;",
        b"&#x;",
        b"&#xZZ;",
        b"&#-1;",
        b"&#xD800;",
        b"&#99999999999;",
        b"\xFF",
    ] {
        assert_eq!(text(unusable), None, "{unusable:?}");
    }
}

#[test]
fn data_is_decoded_whatever_the_white_space_around_it() {
    assert_eq!(
        data(b"\n\t\tZm9v\n\t\tYmE=\n\t\t").as_deref(),
        Some(&b"fooba"[..])
    );
    assert_eq!(data(b"").as_deref(), Some(&b""[..]));
    assert_eq!(data(b"Zm9"), None);
}

#[test]
fn a_written_document_starts_as_a_real_one_does_and_reads_back_the_same() {
    let mut writer = Writer::new();
    writer
        .string("Request", "Pair")
        .string("Odd", "a<b>&c")
        .data("Blob", &[0xFB, 0xFF, 0xFE, 0x00])
        .boolean("Yes", true)
        .boolean("No", false)
        .begin("Record")
        .string("Inner", "x")
        .begin("Deeper")
        .end()
        .end()
        .end()
        .string("Last", "");
    let document = writer.finish();

    assert!(document.starts_with(support::PROLOG.as_bytes()));
    assert!(document.ends_with(b"</dict>\n</plist>\n"));
    let items = read(&document).expect("可以读回");
    assert_eq!(
        items,
        vec![
            owned("Request", Value::String(b"Pair")),
            owned("Odd", Value::String(b"a&lt;b&gt;&amp;c")),
            owned("Blob", Value::Data(b"\n+//+AA==\n")),
            owned("Yes", Value::Bool(true)),
            owned("No", Value::Bool(false)),
            owned("Record", Value::Nested),
            owned("Last", Value::String(b"")),
        ]
    );
    assert_eq!(text(b"a&lt;b&gt;&amp;c").as_deref(), Some("a<b>&c"));
    assert_eq!(data(b"\n+//+AA==\n"), Some(vec![0xFB, 0xFF, 0xFE, 0x00]));
}

#[test]
fn dictionaries_left_open_are_closed_when_the_document_is_finished() {
    let mut writer = Writer::new();
    writer.begin("Outer").begin("Inner").string("Leaf", "x");
    let document = writer.finish();

    assert_eq!(read(&document), Ok(vec![owned("Outer", Value::Nested)]));
    let text = String::from_utf8(document).expect("是文字");
    assert_eq!(text.matches("<dict>").count(), 3);
    assert_eq!(text.matches("</dict>").count(), 3);
}

#[test]
fn long_data_is_written_in_lines_and_reads_back_whole() {
    let mut rng = Rng::new(62_078);
    for len in [0, 1, 2, 3, 50, 51, 52, 1_000] {
        let blob = rng.bytes(len);
        let mut writer = Writer::new();
        writer.data("Blob", &blob);
        let document = writer.finish();

        let items = read(&document).expect("可以读回");
        let Value::Data(raw) = items[0].1 else {
            panic!("应当是数据");
        };
        assert!(raw
            .split(|&byte| byte == b'\n')
            .all(|line| line.len() <= 68));
        assert_eq!(data(raw), Some(blob));
    }
}

#[test]
fn arbitrary_bytes_are_either_read_or_refused() {
    let mut rng = Rng::new(7);
    let alphabet = b"<>/!?-[]&;# \n\tkeydictstringdataplisttruefalsearray=\"1.0\xFF\x00";
    for _ in 0..20_000 {
        let len = rng.below(200) as usize;
        let soup: Vec<u8> = if rng.below(2) == 0 {
            rng.bytes(len)
        } else {
            (0..len)
                .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
                .collect()
        };
        // 读取总会结束：给出的项数不超过输入的字节数。
        if let Ok(items) = entries(&soup) {
            assert!(items.count() <= soup.len());
        }
        let _ = text(&soup);
        let _ = data(&soup);
    }
}

#[test]
fn a_real_request_damaged_anywhere_is_either_read_or_refused() {
    let mut rng = Rng::new(11);
    let whole = support::pair();
    for _ in 0..5_000 {
        let mut damaged = whole.clone();
        match rng.below(3) {
            0 => damaged.truncate(rng.below(whole.len() as u64) as usize),
            1 => {
                let at = rng.below(whole.len() as u64) as usize;
                damaged[at] = rng.below(256) as u8;
            }
            _ => {
                let at = rng.below(whole.len() as u64) as usize;
                let extra = b"<>/!-"[rng.below(5) as usize];
                damaged.insert(at, extra);
            }
        }
        if let Ok(items) = entries(&damaged) {
            assert!(items.count() <= damaged.len());
        }
    }
}
