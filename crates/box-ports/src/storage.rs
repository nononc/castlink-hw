//! 存放处：保存少量须长期保留的内容（例如配对记录），断电时不损坏。
//!
//! 每一种内容如何保存由 [`Format`] 说明：所用的名称、版本，以及编码与解码的方式。一种内容保存为
//! 以该名称命名的一份文件，文件的格式是一层信封：
//!
//! | 偏移 | 字节数 | 内容 |
//! | --- | --- | --- |
//! | 0 | 4 | 标记 `CLBX` |
//! | 4 | 2 | 内容的版本，小端 |
//! | 6 | 不定 | 编码后的内容 |
//! | 末尾 | 4 | 此前全部字节的 CRC-32（多项式与 zlib 相同），小端 |
//!
//! 保存（[`save`]）分四步：把信封写入一份临时文件（名称加后缀 `.new`）；使临时文件落盘；把临时文件改名为
//! 正式的名称，取代原有的文件；使目录的变化落盘。这四步中的任一步之后断电，该名称下读回的或是原有的内容，
//! 或是新的内容，不会是二者的混合，也不会两者皆失；四步全部完成之后断电，读回的是新的内容。
//! 遗留的临时文件不作清理：下一次保存时被清空重写。
//!
//! 读回（[`load`]）时核对信封：标记或校验值不符的，报告为已损坏（[`Fault::Damaged`]）；信封完好而内容
//! 无法按其版本解码的，报告为无法识别（[`Fault::Unrecognised`]）。两种情形均不交出内容。
//!
//! 写入的各步只经由文件系统的几种原语（[`Disk`]）进行，原语由各平台的适配器提供。断电时的表现由用例以
//! 一块假磁盘核对：它记录哪些内容已经落盘，断电时尚未落盘的内容丢失或错乱。
//!
//! [`Keeper`] 是建立在此之上的端口，提供只有要求的边界：状态机交来的每一份内容保存在同一个名称下，
//! 取代先前的一份。保存在提出要求时同步完成，其间不处理其他输入；此类内容只在配对与对端接入时变化。

use std::convert::Infallible;
use std::fmt;
use std::io;

use box_types::{Boundary, Supply};

use crate::{Format, Port};

/// 文件系统的原语。名称是目录中的文件名，不含路径。
pub trait Disk {
    /// 读出一份文件的全部内容。文件不存在时为 `None`。
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>>;

    /// 建立或清空一份文件，并写入内容。返回时内容尚未落盘：此后断电，该文件可能不存在、为空、
    /// 只有一部分内容，或内容错乱。
    fn write(&mut self, name: &str, content: &[u8]) -> io::Result<()>;

    /// 使一份文件已写入的内容落盘。文件在目录中的登记不在其内。
    fn sync(&mut self, name: &str) -> io::Result<()>;

    /// 把一份文件改名，取代该名称下原有的文件。改名不可分割：任一时刻，该名称下或是原有的文件，
    /// 或是改名而来的文件。返回时目录的变化尚未落盘。
    fn rename(&mut self, from: &str, to: &str) -> io::Result<()>;

    /// 使目录的变化（文件的建立与改名）落盘。
    fn sync_directory(&mut self) -> io::Result<()>;
}

/// 信封开头的标记。
const MAGIC: [u8; 4] = *b"CLBX";

/// CRC-32，多项式与 zlib 相同。
fn checksum(bytes: &[u8]) -> u32 {
    let mut value = !0_u32;
    for byte in bytes {
        value ^= u32::from(*byte);
        for _ in 0..8 {
            let low = value & 1;
            value = (value >> 1) ^ (0xEDB8_8320 & low.wrapping_neg());
        }
    }
    !value
}

/// 把版本与编码后的内容装入信封。
fn seal(version: u16, content: &[u8]) -> Vec<u8> {
    let mut sealed = Vec::with_capacity(MAGIC.len() + 2 + content.len() + 4);
    sealed.extend_from_slice(&MAGIC);
    sealed.extend_from_slice(&version.to_le_bytes());
    sealed.extend_from_slice(content);
    let sum = checksum(&sealed);
    sealed.extend_from_slice(&sum.to_le_bytes());
    sealed
}

/// 核对信封，取出版本与编码后的内容。标记或校验值不符时没有。
fn unseal(sealed: &[u8]) -> Option<(u16, &[u8])> {
    let (body, sum) = sealed.split_last_chunk::<4>()?;
    let (version, content) = body.strip_prefix(&MAGIC)?.split_first_chunk::<2>()?;
    (checksum(body) == u32::from_le_bytes(*sum)).then_some((u16::from_le_bytes(*version), content))
}

/// 无法读回一份内容的原因。
#[derive(Debug)]
pub enum Fault {
    /// 文件存在，但标记或校验值不符。
    Damaged,
    /// 信封完好，但内容无法按其中的版本解码。
    Unrecognised { version: u16 },
    /// 文件系统报告了错误。
    Disk(io::Error),
}

impl fmt::Display for Fault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Damaged => write!(formatter, "内容已损坏"),
            Fault::Unrecognised { version } => {
                write!(formatter, "无法识别版本为 {version} 的内容")
            }
            Fault::Disk(error) => write!(formatter, "无法读取：{error}"),
        }
    }
}

/// 读回一种内容。未保存过时为 `None`。
pub fn load<T>(disk: &mut impl Disk, format: &Format<T>) -> Result<Option<T>, Fault> {
    let Some(sealed) = disk.read(format.name).map_err(Fault::Disk)? else {
        return Ok(None);
    };
    let (version, content) = unseal(&sealed).ok_or(Fault::Damaged)?;
    match (format.decode)(version, content) {
        Some(content) => Ok(Some(content)),
        None => Err(Fault::Unrecognised { version }),
    }
}

/// 保存一种内容，取代原有的一份。
///
/// 返回 `Ok` 时新的内容已经落盘。返回错误时，读回的是原有的内容或新的内容，此后断电同样如此。
pub fn save<T>(disk: &mut impl Disk, format: &Format<T>, content: &T) -> io::Result<()> {
    let fresh = format!("{}.new", format.name);
    disk.write(&fresh, &seal(format.version, &(format.encode)(content)))?;
    disk.sync(&fresh)?;
    disk.rename(&fresh, format.name)?;
    disk.sync_directory()
}

/// 以存放处提供一道只有要求的边界 `B`：每一项要求是一份交来保存的内容。
///
/// 保存失败时不终止运行：内容此前已由状态机采用，只是无法保留到下一次上电。最近一次保存是否失败可以查询
/// （[`failure`](Keeper::failure)），至此失败过多少次同样可以查询（[`failures`](Keeper::failures)）：
/// 运行环境据此在运行期间得知每一次失败。
pub struct Keeper<B: Boundary, D> {
    disk: D,
    format: Format<B::Request>,
    failure: Option<io::Error>,
    failures: u64,
}

impl<B: Boundary, D: Disk> Keeper<B, D> {
    pub fn new(disk: D, format: Format<B::Request>) -> Self {
        Keeper {
            disk,
            format,
            failure: None,
            failures: 0,
        }
    }

    /// 最近一次保存失败的原因。尚未保存过，或最近一次保存成功时为 `None`。
    pub fn failure(&self) -> Option<&io::Error> {
        self.failure.as_ref()
    }

    /// 至此保存失败的次数。
    pub fn failures(&self) -> u64 {
        self.failures
    }
}

impl<B, D> Port<B> for Keeper<B, D>
where
    B: Boundary<Notice = Infallible, Lane = Infallible>,
    D: Disk,
{
    fn request(&mut self, request: B::Request) {
        self.failure = save(&mut self.disk, &self.format, &request).err();
        self.failures += u64::from(self.failure.is_some());
    }

    fn poll(&mut self) -> Option<Infallible> {
        None
    }

    fn pull(&mut self, _supply: &mut dyn Supply<Infallible>) -> bool {
        false
    }
}
