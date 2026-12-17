//! 以真实的目录提供存放处：内容保存为一份只允许所有者读写的文件，文件系统拒绝的操作如实报告。

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use adapters_linux::storage::Folder;
use box_ports::storage::{load, save, Fault};
use box_ports::Format;

/// 内容是一串字节，版本为 3。
const NOTES: Format<Vec<u8>> = Format {
    name: "notes",
    version: 3,
    encode: |content| content.clone(),
    decode: |version, content| (version == 3).then(|| content.to_vec()),
};

/// 一个用例专用的目录，用例结束时删除。
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let name = format!("castlink-box-storage-{}-{tag}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).expect("可以建立目录");
        Scratch(path)
    }

    /// 目录中各份文件的名称，按字典序。
    fn listing(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .expect("可以列出目录")
            .map(|entry| entry.expect("可以读取目录项").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // 目录无法删除时不影响用例的结论。
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_folder_keeps_content_in_one_file_that_only_its_owner_may_read_or_write() {
    let scratch = Scratch::new("folder");
    assert_eq!(
        load(&mut Folder::new(&scratch.0), &NOTES).expect("可以读取"),
        None
    );

    for content in [b"first".to_vec(), b"second, longer".to_vec(), b"3".to_vec()] {
        save(&mut Folder::new(&scratch.0), &NOTES, &content).expect("可以保存");

        // 另行打开同一个目录，读回的是最近保存的一份。
        let read = load(&mut Folder::new(&scratch.0), &NOTES).expect("可以读取");
        assert_eq!(read, Some(content));
        assert_eq!(scratch.listing(), ["notes"]);
    }

    let mode = fs::metadata(scratch.0.join("notes"))
        .expect("文件存在")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_folder_replaces_a_temporary_file_left_by_an_interrupted_save() {
    let scratch = Scratch::new("leftover");
    fs::write(
        scratch.0.join("notes.new"),
        b"half written, much longer than what follows",
    )
    .expect("可以写入");

    save(&mut Folder::new(&scratch.0), &NOTES, &b"whole".to_vec()).expect("可以保存");

    let read = load(&mut Folder::new(&scratch.0), &NOTES).expect("可以读取");
    assert_eq!(read, Some(b"whole".to_vec()));
    assert_eq!(scratch.listing(), ["notes"]);
}

#[test]
fn what_the_file_system_refuses_is_reported() {
    let scratch = Scratch::new("refused");

    // 名称之下是一个目录，无法作为文件读出。
    fs::create_dir(scratch.0.join("notes")).expect("可以建立目录");
    assert!(matches!(
        load(&mut Folder::new(&scratch.0), &NOTES),
        Err(Fault::Disk(_))
    ));
    // 临时文件可以写入并落盘，但无法改名为一个目录的名称。
    assert!(save(&mut Folder::new(&scratch.0), &NOTES, &Vec::new()).is_err());

    // 目录不存在时无法建立文件。
    let missing = scratch.0.join("missing");
    let error = save(&mut Folder::new(&missing), &NOTES, &Vec::new()).expect_err("目录不存在");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}
