//! 表单内容的读写：浏览器写出的形式可以读出；写出的内容读回后不变；不合格式的内容不予采用。

use box_sim::{sweep, Rng};
use link_http::form::{encode, field};

#[test]
fn what_a_browser_submits_is_read_item_by_item() {
    // 浏览器提交「name=前排 的屏&pin=3939」：汉字按 UTF-8 逐字节转义，空格写作加号。
    let form = b"name=%E5%89%8D%E6%8E%92+%e7%9a%84%E5%B1%8F&pin=3939&empty=&bare";

    assert_eq!(field(form, "name").as_deref(), Some("前排 的屏"));
    assert_eq!(field(form, "pin").as_deref(), Some("3939"));
    // 取值为空的一项与只有名称的一项，取值均为空；没有的一项没有取值。
    assert_eq!(field(form, "empty").as_deref(), Some(""));
    assert_eq!(field(form, "bare").as_deref(), Some(""));
    assert_eq!(field(form, "absent"), None);
    assert_eq!(field(b"", "name"), None);
}

#[test]
fn of_several_items_with_one_name_the_first_is_read_and_names_are_unescaped_too() {
    assert_eq!(field(b"pin=1111&pin=2222", "pin").as_deref(), Some("1111"));
    // 名称同样经过转义；取值中的等号属于取值。
    assert_eq!(field(b"a%20b=c=d", "a b").as_deref(), Some("c=d"));
    assert_eq!(field(b"a+b=%26%3D%2B%25", "a b").as_deref(), Some("&=+%"));
}

#[test]
fn an_item_that_cannot_be_unescaped_is_not_read() {
    // 转义不完整、不是十六进制、还原之后不是 UTF-8。
    for value in ["%", "%4", "%4G", "%G4", "abc%", "%FF", "%E5%89"] {
        let form = format!("name={value}&pin=3939");
        assert_eq!(field(form.as_bytes(), "name"), None, "{value}");
        // 其余各项不受影响。
        assert_eq!(field(form.as_bytes(), "pin").as_deref(), Some("3939"));
    }
    // 名称无法还原的一项不计：其后同名的一项仍然读出。
    assert_eq!(field(b"%ZZ=1&name=2", "name").as_deref(), Some("2"));
    // 未经转义的字节同样须为 UTF-8。
    assert_eq!(field(b"name=\xFF", "name"), None);
}

#[test]
fn what_is_written_reads_back_unchanged() {
    assert_eq!(
        encode(&[("name", "前排 的屏"), ("pin", "39-39_~.")]),
        "name=%E5%89%8D%E6%8E%92+%E7%9A%84%E5%B1%8F&pin=39-39_~."
    );
    assert_eq!(encode(&[]), "");

    sweep(0..300, |seed| {
        let mut rng = Rng::new(seed);
        let text = |rng: &mut Rng| {
            let len = rng.below(12);
            let pick = |rng: &mut Rng| match rng.below(4) {
                0 => char::from(b' ' + rng.below(95) as u8),
                1 => ['&', '=', '+', '%'][rng.below(4) as usize],
                2 => char::from_u32(0x4E00 + rng.below(0x100) as u32).expect("是汉字"),
                _ => char::from(rng.below(0x80) as u8),
            };
            (0..len).map(|_| pick(rng)).collect::<String>()
        };
        let (first, second, value) = (text(&mut rng), text(&mut rng), text(&mut rng));
        let other = text(&mut rng);
        let form = encode(&[(&first, &value), (&second, &other)]);

        assert_eq!(field(form.as_bytes(), &first), Some(value), "种子 {seed}");
        if second != first {
            assert_eq!(field(form.as_bytes(), &second), Some(other), "种子 {seed}");
        }
        // 写出的内容只含不需转义的字符、加号、百分号与分隔各项的符号。
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~+%&=".contains(&byte);
        assert!(form.bytes().all(plain), "种子 {seed}：{form}");
    });
}

#[test]
fn arbitrary_bytes_are_read_without_panicking() {
    sweep(0..300, |seed| {
        let mut rng = Rng::new(seed);
        let len = rng.below(40) as usize;
        let alphabet = b"%&=+aF0\xE5\x89\x8D\xFF ";
        let form: Vec<u8> = (0..len)
            .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
            .collect();
        for name in ["a", "F", "", "a a"] {
            let _ = field(&form, name);
        }
    });
}
