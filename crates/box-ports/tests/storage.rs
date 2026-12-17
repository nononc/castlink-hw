//! 存放处：文件的格式、读回时的核对、在任一步之后断电时的表现，以及建立在其上的端口。
//!
//! 断电的用例使用一块假磁盘（[`Platter`]）：它分别记录每份文件此刻的内容与已落盘的内容、此刻的目录与
//! 已落盘的目录。断电时，尚未落盘的内容随种子成为原有的内容、新的内容、新内容的一段、全零或乱码；
//! 尚未落盘的目录变化按发生的先后只有前面的一段生效。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::io;
use std::rc::Rc;

use box_ports::storage::{load, save, Disk, Fault, Keeper};
use box_ports::{Format, Port};
use box_sim::Rng;
use box_types::{Boundary, Segments};

/// 内容是一串字节，版本为 3。
const NOTES: Format<Vec<u8>> = Format {
    name: "notes",
    version: 3,
    encode: |content| content.clone(),
    decode: |version, content| (version == 3).then(|| content.to_vec()),
};

/// 一份文件：此刻的内容，以及已落盘的内容（从未落盘时没有）。
struct Sheet {
    settled: Option<Vec<u8>>,
    current: Vec<u8>,
}

/// 目录的一项变化。
enum Change {
    Create(String, usize),
    Rename(String, String),
}

/// 假磁盘。
#[derive(Default)]
struct Platter {
    sheets: Vec<Sheet>,
    /// 此刻的目录：名称与文件的编号。
    names: BTreeMap<String, usize>,
    /// 已落盘的目录。
    settled: BTreeMap<String, usize>,
    /// 尚未落盘的目录变化，按发生的先后。
    pending: Vec<Change>,
    /// 已执行的原语的个数。
    done: usize,
    /// 再执行这样多个原语之后断电；此后的原语不产生任何效果并报告错误。
    budget: Option<usize>,
    /// 第几个原语（自 0 起）不产生任何效果并报告错误。
    failing: Option<usize>,
}

impl Platter {
    /// 每个原语开始时调用：已断电或轮到出错的一个时报告错误。
    fn step(&mut self) -> io::Result<()> {
        if self.budget == Some(0) {
            return Err(io::Error::other("已断电"));
        }
        self.budget = self.budget.map(|left| left - 1);
        self.done += 1;
        if self.failing == Some(self.done - 1) {
            return Err(io::Error::other("磁盘报告错误"));
        }
        Ok(())
    }

    fn sheet(&mut self, name: &str) -> io::Result<&mut Sheet> {
        let number = *self.names.get(name).ok_or(io::ErrorKind::NotFound)?;
        Ok(&mut self.sheets[number])
    }

    /// 此刻一份文件的内容。
    fn file(&self, name: &str) -> Option<&[u8]> {
        let number = *self.names.get(name)?;
        Some(&self.sheets[number].current)
    }

    /// 把一份文件此刻的内容与已落盘的内容一并换成 `content`。
    fn plant(&mut self, name: &str, content: &[u8]) {
        self.sheets.push(Sheet {
            settled: Some(content.to_vec()),
            current: content.to_vec(),
        });
        self.names.insert(name.to_string(), self.sheets.len() - 1);
        self.settled = self.names.clone();
    }

    /// 断电后重新上电：尚未落盘的内容与目录变化随 `rng` 取舍，此后磁盘上的状态即为已落盘的状态。
    fn lose_power(&mut self, rng: &mut Rng) {
        let mut names = std::mem::take(&mut self.settled);
        let applied = rng.below(self.pending.len() as u64 + 1) as usize;
        for change in self.pending.drain(..).take(applied) {
            match change {
                Change::Create(name, number) => {
                    names.insert(name, number);
                }
                Change::Rename(from, to) => {
                    let number = names.remove(&from).expect("改名的文件此前已建立");
                    names.insert(to, number);
                }
            }
        }
        for sheet in &mut self.sheets {
            if sheet.settled.as_ref() != Some(&sheet.current) {
                let len = sheet.current.len();
                sheet.current = match rng.below(5) {
                    0 => sheet.settled.take().unwrap_or_default(),
                    1 => std::mem::take(&mut sheet.current),
                    2 => sheet.current[..rng.below(len as u64 + 1) as usize].to_vec(),
                    3 => vec![0; len],
                    _ => rng.bytes(len),
                };
            }
            sheet.settled = Some(sheet.current.clone());
        }
        self.settled = names.clone();
        self.names = names;
        self.budget = None;
        self.failing = None;
    }
}

impl Disk for Platter {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.file(name).map(<[u8]>::to_vec))
    }

    fn write(&mut self, name: &str, content: &[u8]) -> io::Result<()> {
        self.step()?;
        if !self.names.contains_key(name) {
            self.sheets.push(Sheet {
                settled: None,
                current: Vec::new(),
            });
            let number = self.sheets.len() - 1;
            self.names.insert(name.to_string(), number);
            self.pending.push(Change::Create(name.to_string(), number));
        }
        self.sheet(name)?.current = content.to_vec();
        Ok(())
    }

    fn sync(&mut self, name: &str) -> io::Result<()> {
        self.step()?;
        let sheet = self.sheet(name)?;
        sheet.settled = Some(sheet.current.clone());
        Ok(())
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        self.step()?;
        let number = self.names.remove(from).ok_or(io::ErrorKind::NotFound)?;
        self.names.insert(to.to_string(), number);
        self.pending
            .push(Change::Rename(from.to_string(), to.to_string()));
        Ok(())
    }

    fn sync_directory(&mut self) -> io::Result<()> {
        self.step()?;
        self.settled = self.names.clone();
        self.pending.clear();
        Ok(())
    }
}

/// 一次保存执行的原语的个数。
fn steps_of_a_save() -> usize {
    let mut platter = Platter::default();
    save(&mut platter, &NOTES, &b"x".to_vec()).expect("可以保存");
    platter.done
}

/// CRC-32，多项式与 zlib 相同；与被测的实现各自写成。
fn crc32(bytes: &[u8]) -> u32 {
    let mut value = 0xFFFF_FFFF_u32;
    for byte in bytes {
        value ^= u32::from(*byte);
        for _ in 0..8 {
            value = if value & 1 == 1 {
                (value >> 1) ^ 0xEDB8_8320
            } else {
                value >> 1
            };
        }
    }
    value ^ 0xFFFF_FFFF
}

#[test]
fn a_saved_file_is_the_mark_the_version_the_content_and_a_checksum() {
    let lettered: Format<Vec<u8>> = Format {
        version: 0x0102,
        ..NOTES
    };
    let mut platter = Platter::default();

    save(&mut platter, &lettered, &b"abc".to_vec()).expect("可以保存");
    assert_eq!(
        platter.file("notes").expect("文件已建立"),
        [b'C', b'L', b'B', b'X', 0x02, 0x01, b'a', b'b', b'c', 0xD1, 0xBE, 0x74, 0x44]
    );
    // 临时文件已改名为正式的名称，不再存在。
    assert_eq!(platter.file("notes.new"), None);

    let blank: Format<Vec<u8>> = Format {
        version: 0,
        ..NOTES
    };
    save(&mut platter, &blank, &Vec::new()).expect("可以保存");
    assert_eq!(
        platter.file("notes").expect("文件已建立"),
        [b'C', b'L', b'B', b'X', 0, 0, 0x97, 0x83, 0xBF, 0xF6]
    );
}

#[test]
fn what_was_saved_is_read_back_and_a_later_save_replaces_it() {
    let mut platter = Platter::default();
    assert_eq!(load(&mut platter, &NOTES).expect("可以读取"), None);

    for content in [b"first".to_vec(), Vec::new(), vec![0xA5; 70_000]] {
        save(&mut platter, &NOTES, &content).expect("可以保存");
        assert_eq!(load(&mut platter, &NOTES).expect("可以读取"), Some(content));
    }
}

#[test]
fn a_file_changed_in_any_bit_cut_short_or_extended_is_damaged() {
    let mut platter = Platter::default();
    save(&mut platter, &NOTES, &b"paired".to_vec()).expect("可以保存");
    let sealed = platter.file("notes").expect("文件已建立").to_vec();
    let mut damaged = |content: &[u8]| {
        platter.plant("notes", content);
        matches!(load(&mut platter, &NOTES), Err(Fault::Damaged))
    };

    for bit in 0..sealed.len() * 8 {
        let mut changed = sealed.clone();
        changed[bit / 8] ^= 1 << (bit % 8);
        assert!(damaged(&changed), "第 {bit} 位改变之后");
    }
    for len in 0..sealed.len() {
        assert!(damaged(&sealed[..len]), "只剩 {len} 个字节时");
    }
    assert!(damaged(&[sealed.as_slice(), &[0]].concat()));
}

#[test]
fn a_file_with_another_mark_is_damaged_even_though_its_checksum_fits() {
    let fitting = |body: &[u8]| [body, &crc32(body).to_le_bytes()].concat();
    let mut platter = Platter::default();

    // 先确认由用例拼出的信封可以读回，再只改动标记。
    platter.plant("notes", &fitting(b"CLBX\x03\x00kept"));
    assert_eq!(
        load(&mut platter, &NOTES).expect("可以读取"),
        Some(b"kept".to_vec())
    );
    platter.plant("notes", &fitting(b"CLBY\x03\x00kept"));
    assert!(matches!(load(&mut platter, &NOTES), Err(Fault::Damaged)));
}

#[test]
fn content_of_a_version_the_format_cannot_decode_is_unrecognised() {
    let later: Format<Vec<u8>> = Format {
        version: 4,
        ..NOTES
    };
    let mut platter = Platter::default();
    save(&mut platter, &later, &b"newer".to_vec()).expect("可以保存");

    assert!(matches!(
        load(&mut platter, &NOTES),
        Err(Fault::Unrecognised { version: 4 })
    ));
}

#[test]
fn the_reasons_content_cannot_be_read_back_are_worded() {
    assert_eq!(Fault::Damaged.to_string(), "内容已损坏");
    assert_eq!(
        Fault::Unrecognised { version: 7 }.to_string(),
        "无法识别版本为 7 的内容"
    );
    assert_eq!(
        Fault::Disk(io::Error::other("介质错误")).to_string(),
        "无法读取：介质错误"
    );
}

#[test]
fn whenever_power_is_lost_what_reads_back_is_the_previous_content_or_the_new_one() {
    let steps = steps_of_a_save();
    let new = b"the phone paired just now".to_vec();
    // 各种结局出现的次数：读回原有的内容、读回新的内容。
    let mut outcomes = [0_u32; 2];

    for previous in [None, Some(b"the phones paired before".to_vec())] {
        for cut in 0..=steps {
            for seed in 0..400 {
                let mut rng = Rng::new(seed);
                let mut platter = Platter::default();
                if let Some(previous) = &previous {
                    save(&mut platter, &NOTES, previous).expect("可以保存");
                }

                platter.budget = Some(cut);
                let saved = save(&mut platter, &NOTES, &new);
                assert_eq!(saved.is_ok(), cut == steps);
                platter.lose_power(&mut rng);

                let read = load(&mut platter, &NOTES)
                    .unwrap_or_else(|fault| panic!("第 {cut} 步之后断电，种子 {seed}：{fault}"));
                if read.as_ref() == Some(&new) {
                    outcomes[1] += 1;
                } else {
                    assert_eq!(read, previous, "第 {cut} 步之后断电，种子 {seed}");
                    assert!(saved.is_err(), "保存已经返回，断电后却读回原有的内容");
                    outcomes[0] += 1;
                }
            }
        }
    }

    // 两种结局都出现过：断电的时机确实落在保存的过程之中。
    assert!(outcomes.iter().all(|times| *times > 0), "{outcomes:?}");
}

#[test]
fn saves_interrupted_again_and_again_leave_nothing_but_content_that_was_handed_over() {
    let steps = steps_of_a_save() as u64;

    for seed in 0..200 {
        let mut rng = Rng::new(seed);
        let mut platter = Platter::default();
        // 此刻断电之后可能读回的各份内容：最近一次确知已落盘的一份，以及此后未能完成的各次保存交来的内容。
        let mut possible: Vec<Option<Vec<u8>>> = vec![None];

        for round in 0..60 {
            let before = load(&mut platter, &NOTES).expect("可以读取");
            let len = rng.below(40) as usize;
            let new = Some(rng.bytes(len));
            // 三种情形：断电于保存的中途；某一步出错；保存完成。
            match rng.below(3) {
                0 => platter.budget = Some(rng.below(steps) as usize),
                1 => platter.failing = Some(platter.done + rng.below(steps) as usize),
                _ => {}
            }
            let saved = save(&mut platter, &NOTES, new.as_ref().expect("有内容")).is_ok();
            if saved {
                possible.clear();
            }
            possible.push(new.clone());
            let powered = platter.budget != Some(0) && rng.below(4) == 0;
            if !powered {
                platter.lose_power(&mut rng);
            }

            let read = load(&mut platter, &NOTES)
                .unwrap_or_else(|fault| panic!("种子 {seed} 第 {round} 轮：{fault}"));
            if saved {
                assert_eq!(read, new, "种子 {seed} 第 {round} 轮");
            } else if powered {
                // 未断电时，一次未能完成的保存或者没有生效，或者已经生效。
                assert!(read == before || read == new, "种子 {seed} 第 {round} 轮");
            } else {
                assert!(possible.contains(&read), "种子 {seed} 第 {round} 轮");
            }
            if !powered {
                possible = vec![read];
            }
        }
    }
}

#[test]
fn a_step_that_fails_is_reported_and_what_reads_back_is_the_previous_content_or_the_new_one() {
    let previous = b"before".to_vec();
    let new = b"after".to_vec();
    let mut read_back = Vec::new();

    for failing in 0..steps_of_a_save() {
        let mut platter = Platter::default();
        save(&mut platter, &NOTES, &previous).expect("可以保存");

        platter.failing = Some(platter.done + failing);
        let error = save(&mut platter, &NOTES, &new).expect_err("其中一步出错");
        assert_eq!(error.to_string(), "磁盘报告错误");
        // 出错之后的各步不再执行。
        assert_eq!(platter.done, steps_of_a_save() + failing + 1);

        read_back.push(load(&mut platter, &NOTES).expect("可以读取"));
    }

    // 写入、落盘、改名三步出错时仍是原有的内容；目录落盘出错时改名已经生效。
    assert_eq!(
        read_back,
        [
            Some(previous.clone()),
            Some(previous.clone()),
            Some(previous),
            Some(new)
        ]
    );
}

/// 只有要求的边界：每一项要求是一份交来保存的内容。
enum Notes {}

impl Boundary for Notes {
    type Request = Vec<u8>;
    type Notice = Infallible;
    type Lane = Infallible;
}

/// 与用例共用的一块假磁盘：端口持有它期间，用例仍可查看与设置。
#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Platter>>);

impl Disk for Shared {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        self.0.borrow_mut().read(name)
    }

    fn write(&mut self, name: &str, content: &[u8]) -> io::Result<()> {
        self.0.borrow_mut().write(name, content)
    }

    fn sync(&mut self, name: &str) -> io::Result<()> {
        self.0.borrow_mut().sync(name)
    }

    fn rename(&mut self, from: &str, to: &str) -> io::Result<()> {
        self.0.borrow_mut().rename(from, to)
    }

    fn sync_directory(&mut self) -> io::Result<()> {
        self.0.borrow_mut().sync_directory()
    }
}

#[test]
fn a_keeper_saves_each_content_handed_to_it() {
    let mut disk = Shared::default();
    let mut keeper: Keeper<Notes, Shared> = Keeper::new(disk.clone(), NOTES);
    assert!(keeper.failure().is_none());

    for content in [b"one phone".to_vec(), b"two phones".to_vec()] {
        keeper.request(content.clone());

        assert!(keeper.failure().is_none());
        let read = load(&mut disk, &NOTES).expect("可以读取");
        assert_eq!(read, Some(content));
    }

    // 该边界没有报告，也没有可以发出数据的通道。
    assert!(keeper.poll().is_none());
    let mut supply = |lane: Infallible, _: usize, _: &mut Segments| match lane {};
    assert!(!keeper.pull(&mut supply));
}

#[test]
fn a_keeper_remembers_that_the_latest_save_failed_until_one_succeeds() {
    let mut disk = Shared::default();
    let mut keeper: Keeper<Notes, Shared> = Keeper::new(disk.clone(), NOTES);

    // 第一步即出错：保存失败，端口仍然接受此后的要求。
    assert_eq!(keeper.failures(), 0);
    disk.0.borrow_mut().failing = Some(0);
    keeper.request(b"lost".to_vec());
    let failure = keeper.failure().expect("保存失败");
    assert_eq!(failure.to_string(), "磁盘报告错误");
    assert_eq!(keeper.failures(), 1);
    assert_eq!(load(&mut disk, &NOTES).expect("可以读取"), None);

    keeper.request(b"kept".to_vec());
    assert!(keeper.failure().is_none());
    let read = load(&mut disk, &NOTES).expect("可以读取");
    assert_eq!(read, Some(b"kept".to_vec()));
    // 失败的次数只增不减：运行环境据此得知此后的每一次失败。
    assert_eq!(keeper.failures(), 1);
    let next = disk.0.borrow().done;
    disk.0.borrow_mut().failing = Some(next);
    keeper.request(b"lost again".to_vec());
    assert_eq!(keeper.failures(), 2);
}
