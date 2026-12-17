//! 启动时读回须保留的内容：配件的身份尚未保存过时生成并保存，此后沿用；已配对的手机无法读回时按没有处理；
//! 使用者在配置页上提出的更改保存之后，下一次读回的即是更改之后的内容。

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, UNIX_EPOCH};

use box_ports::storage::{load, save, Disk};
use box_runtime::carplay::{
    amend, epoch, restore, Identity, Phones, Preferences, IDENTITY, PHONES, PREFERENCES,
};
use box_runtime::console::Change;

/// 内存中的磁盘。`refusing` 为真时拒绝写入。
#[derive(Default)]
struct Memory {
    files: BTreeMap<String, Vec<u8>>,
    refusing: bool,
}

impl Disk for Memory {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.files.get(name).cloned())
    }

    fn write(&mut self, name: &str, content: &[u8]) -> io::Result<()> {
        if self.refusing {
            return Err(io::Error::other("磁盘拒绝写入"));
        }
        self.files.insert(name.to_string(), content.to_vec());
        Ok(())
    }

    fn sync(&mut self, _name: &str) -> io::Result<()> {
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        let content = self.files.remove(from).ok_or(io::ErrorKind::NotFound)?;
        self.files.insert(to.to_string(), content);
        Ok(())
    }

    fn sync_directory(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 生成身份所用的随机字节。
fn random() -> io::Result<([u8; 16], [u8; 32])> {
    Ok(([0x11; 16], [0x22; 32]))
}

/// 不应当被取用的随机字节。
fn unwanted() -> io::Result<([u8; 16], [u8; 32])> {
    panic!("身份已保存过，不应当重新生成");
}

#[test]
fn an_identity_is_generated_and_saved_once_and_used_from_then_on() {
    let mut disk = Memory::default();

    let first = restore(&mut disk, random).expect("可以读回");

    assert!(first.fresh);
    let generated = Identity::generate([0x11; 16], [0x22; 32]);
    assert_eq!(first.identity.id(), generated.id());
    assert_eq!(first.identity.public(), generated.public());
    assert_eq!(first.known(), Phones::new());
    assert_eq!(
        first.lines(),
        ["配件的身份：新生成并已保存", "已配对的手机：0 部"]
    );

    // 再次启动：沿用保存的一份，不取用随机字节。
    let second = restore(&mut disk, unwanted).expect("可以读回");
    assert!(!second.fresh);
    assert_eq!(second.identity.public(), generated.public());
    assert_eq!(
        second.lines(),
        ["配件的身份：沿用已保存的一份", "已配对的手机：0 部"]
    );
}

#[test]
fn the_phones_paired_before_are_read_back() {
    let mut disk = Memory::default();
    restore(&mut disk, random).expect("可以读回");
    let mut phones = Phones::new();
    phones.remember(b"phone-a", [1; 32]);
    phones.remember(b"phone-b", [2; 32]);
    save(&mut disk, &PHONES, &phones).expect("可以保存");

    let restored = restore(&mut disk, unwanted).expect("可以读回");

    assert_eq!(restored.known(), phones);
    assert_eq!(restored.lines()[1], "已配对的手机：2 部");
}

#[test]
fn phones_that_cannot_be_read_back_count_as_none_and_the_reason_is_told() {
    let mut disk = Memory::default();
    restore(&mut disk, random).expect("可以读回");
    disk.files
        .insert(PHONES.name.to_string(), b"damaged".to_vec());

    let restored = restore(&mut disk, unwanted).expect("身份可以读回");

    assert!(restored.phones.is_err());
    assert_eq!(restored.known(), Phones::new());
    assert_eq!(
        restored.lines()[1],
        "已配对的手机无法读回（内容已损坏），按没有处理"
    );
}

#[test]
fn an_identity_that_cannot_be_read_back_generated_or_saved_is_an_error() {
    // 无法读回：不以另一份身份运行。
    let mut disk = Memory::default();
    disk.files
        .insert(IDENTITY.name.to_string(), b"damaged".to_vec());
    let error = restore(&mut disk, unwanted).err().expect("无法读回");
    assert_eq!(error.to_string(), "配件的身份无法读回：内容已损坏");
    assert_eq!(disk.files[IDENTITY.name], b"damaged");

    // 无法取得随机字节：不保存任何内容。
    let mut disk = Memory::default();
    let failing = || Err(io::Error::other("没有随机字节"));
    let error = restore(&mut disk, failing).err().expect("无法生成");
    assert_eq!(error.to_string(), "没有随机字节");
    assert!(disk.files.is_empty());

    // 无法保存。
    let mut disk = Memory {
        refusing: true,
        ..Memory::default()
    };
    let error = restore(&mut disk, random).err().expect("无法保存");
    assert_eq!(error.to_string(), "磁盘拒绝写入");
}

fn preferences(name: Option<&str>, pin: Option<&str>) -> Preferences {
    Preferences {
        name: name.map(str::to_string),
        pin: pin.map(str::to_string),
    }
}

#[test]
fn what_the_user_changed_is_saved_item_by_item_and_reads_back_unchanged() {
    let cases = [
        (preferences(None, None), &b""[..]),
        (
            preferences(Some("后排"), None),
            b"\x01\x06\xE5\x90\x8E\xE6\x8E\x92",
        ),
        (preferences(None, Some("2468")), b"\x02\x042468"),
        (
            preferences(Some("a"), Some("2468")),
            b"\x01\x01a\x02\x042468",
        ),
        (preferences(Some(""), None), b"\x01\x00"),
    ];
    for (chosen, encoded) in cases {
        assert_eq!(chosen.encode(), encoded, "{chosen:?}");
        let version = Preferences::VERSION;
        assert_eq!(Preferences::decode(version, encoded), Some(chosen.clone()));
        // 其他版本的内容无法识别。
        assert_eq!(Preferences::decode(version + 1, encoded), None);
    }
    // 各项的先后不限。
    let swapped = Preferences::decode(1, b"\x02\x042468\x01\x01a");
    assert_eq!(swapped, Some(preferences(Some("a"), Some("2468"))));

    // 截断、无法识别的项、重复的项、不是文字的项。
    for damaged in [
        &b"\x01"[..],
        b"\x01\x05abc",
        b"\x03\x01a",
        b"\x01\x01a\x01\x01b",
        b"\x02\x042468\x02\x00",
        b"\x01\x02\xE5\x90",
    ] {
        assert_eq!(Preferences::decode(1, damaged), None, "{damaged:?}");
    }
}

#[test]
fn what_the_user_changed_is_read_back_and_told_without_the_pin() {
    let mut disk = Memory::default();
    let first = restore(&mut disk, random).expect("可以读回");
    // 没有更改过：没有相应的一行。
    assert_eq!(first.chosen(), Preferences::default());
    assert_eq!(first.lines().len(), 2);

    let told = |disk: &mut Memory, chosen: &Preferences| {
        save(disk, &PREFERENCES, chosen).expect("可以保存");
        let restored = restore(disk, unwanted).expect("可以读回");
        assert_eq!(restored.chosen(), *chosen);
        restored.lines()[2..].to_vec()
    };
    let both = preferences(Some("后排的屏"), Some("2468"));
    assert_eq!(
        told(&mut disk, &both),
        ["使用者更改过的设定：名称「后排的屏」、配对口令"]
    );
    let named = preferences(Some("后排的屏"), None);
    assert_eq!(
        told(&mut disk, &named),
        ["使用者更改过的设定：名称「后排的屏」"]
    );
    let pinned = preferences(None, Some("2468"));
    assert_eq!(told(&mut disk, &pinned), ["使用者更改过的设定：配对口令"]);
    assert!(told(&mut disk, &Preferences::default()).is_empty());

    // 无法读回：按没有更改过处理，并说明原因；身份与已配对的手机不受影响。
    disk.files
        .insert(PREFERENCES.name.to_string(), b"damaged".to_vec());
    let restored = restore(&mut disk, unwanted).expect("身份可以读回");
    assert!(restored.preferences.is_err());
    assert_eq!(restored.chosen(), Preferences::default());
    assert_eq!(
        restored.lines()[2..],
        ["使用者更改过的设定无法读回（内容已损坏），沿用配置给出的取值"]
    );
}

#[test]
fn a_change_is_saved_so_that_the_next_restore_gives_what_was_changed() {
    let mut disk = Memory::default();
    restore(&mut disk, random).expect("可以读回");
    let mut phones = Phones::new();
    phones.remember(b"phone-a", [1; 32]);
    save(&mut disk, &PHONES, &phones).expect("可以保存");
    let chosen = |disk: &mut Memory| restore(disk, unwanted).expect("可以读回").chosen();

    // 更改其中一项时，此前更改过的另一项保留。
    amend(&mut disk, &Change::Name("后排的屏".to_string())).expect("可以保存");
    assert_eq!(chosen(&mut disk), preferences(Some("后排的屏"), None));
    amend(&mut disk, &Change::Pin("2468".to_string())).expect("可以保存");
    assert_eq!(
        chosen(&mut disk),
        preferences(Some("后排的屏"), Some("2468"))
    );
    amend(&mut disk, &Change::Name("前排的屏".to_string())).expect("可以保存");
    assert_eq!(
        chosen(&mut disk),
        preferences(Some("前排的屏"), Some("2468"))
    );
    // 已配对的手机不受这两项更改影响。
    assert_eq!(
        restore(&mut disk, unwanted).expect("可以读回").known(),
        phones
    );

    // 忘记已配对的手机：记录是空的，更改过的设定与配件的身份不变。
    let identity = disk.files[IDENTITY.name].clone();
    amend(&mut disk, &Change::Forget).expect("可以保存");
    let restored = restore(&mut disk, unwanted).expect("可以读回");
    assert_eq!(restored.known(), Phones::new());
    assert_eq!(restored.lines()[1], "已配对的手机：0 部");
    assert_eq!(
        restored.chosen(),
        preferences(Some("前排的屏"), Some("2468"))
    );
    assert_eq!(disk.files[IDENTITY.name], identity);
    assert_eq!(
        load(&mut disk, &PHONES).expect("可以读取"),
        Some(Phones::new())
    );

    // 此前保存的设定无法读回时按没有更改过处理：新的一项仍然保存。
    disk.files
        .insert(PREFERENCES.name.to_string(), b"damaged".to_vec());
    amend(&mut disk, &Change::Pin("1357".to_string())).expect("可以保存");
    assert_eq!(chosen(&mut disk), preferences(None, Some("1357")));
}

#[test]
fn a_change_that_cannot_be_saved_is_an_error_and_what_was_saved_stays() {
    let mut disk = Memory::default();
    restore(&mut disk, random).expect("可以读回");
    amend(&mut disk, &Change::Name("后排的屏".to_string())).expect("可以保存");
    let mut phones = Phones::new();
    phones.remember(b"phone-a", [1; 32]);
    save(&mut disk, &PHONES, &phones).expect("可以保存");
    disk.refusing = true;

    for change in [
        Change::Name("前排的屏".to_string()),
        Change::Pin("2468".to_string()),
        Change::Forget,
    ] {
        let error = amend(&mut disk, &change).expect_err("无法保存");
        assert_eq!(error.to_string(), "磁盘拒绝写入");
    }

    let restored = restore(&mut disk, unwanted).expect("可以读回");
    assert_eq!(restored.chosen(), preferences(Some("后排的屏"), None));
    assert_eq!(restored.known(), phones);
}

#[test]
fn the_moment_the_clock_started_is_told_in_the_form_time_sync_uses() {
    // 1970 年在 1900 年之后 2 208 988 800 秒；不足一秒的部分以 2 的 32 次方分之一计。
    let half_past = UNIX_EPOCH + Duration::from_millis(1_500);
    assert_eq!(epoch(half_past).0, (2_208_988_801 << 32) + (1 << 31));
    // 操作系统的时钟早于 1970 年时按 1970 年计。
    let before = UNIX_EPOCH - Duration::from_secs(3_600);
    assert_eq!(epoch(before).0, 2_208_988_800 << 32);
}
