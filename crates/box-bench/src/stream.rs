use bytes::{BufMut, BytesMut};
use proto_carplay::screen::{Key, Writer};

/// 合成画面流的参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub frames_per_second: u32,
    pub bits_per_second: u32,
    /// 关键帧的间隔，以帧数计。
    pub keyframe_interval: u32,
}

impl Shape {
    /// 1080p 常用的一组参数：每秒 30 帧、8 兆比特，每两秒一个关键帧。
    pub const TYPICAL: Shape = Shape {
        frames_per_second: 30,
        bits_per_second: 8_000_000,
        keyframe_interval: 60,
    };

    /// 关键帧的大小相对于其余各帧的倍数。
    const KEYFRAME_WEIGHT: u64 = 8;

    /// 第 `index` 帧的画面数据的字节数。各帧合计与码率相符。
    fn picture_bytes(&self, index: u64) -> usize {
        let interval = u64::from(self.keyframe_interval.max(1));
        let per_interval = u64::from(self.bits_per_second) / 8 * interval
            / u64::from(self.frames_per_second.max(1));
        let ordinary = per_interval / (interval - 1 + Shape::KEYFRAME_WEIGHT);
        let bytes = if self.is_keyframe(index) {
            ordinary * Shape::KEYFRAME_WEIGHT
        } else {
            ordinary
        };
        usize::try_from(bytes.max(1)).unwrap_or(usize::MAX)
    }

    fn is_keyframe(&self, index: u64) -> bool {
        index.is_multiple_of(u64::from(self.keyframe_interval.max(1)))
    }
}

const SEQUENCE_SET: &[u8] = &[0x67, 0x64, 0x00, 0x28, 0xAC, 0x2B, 0x40, 0x3C];
const PICTURE_SET: &[u8] = &[0x68, 0xEE, 0x3C, 0xB0];
const SUPPLEMENTAL: &[u8] = &[0x06, 0x05, 0x04, 0xAA, 0xBB, 0xCC, 0xDD, 0x80];
const KEY_PICTURE: u8 = 0x65;
const ORDINARY_PICTURE: u8 = 0x41;

/// 合成的画面流：手机一侧。
///
/// 关键帧由序列参数集、图像参数集、增强信息与画面组成，其余各帧只有画面。画面数据不含零字节，
/// 因此其中不会出现起始码。
pub struct Stream {
    shape: Shape,
    writer: Writer,
    index: u64,
    /// 明文访问单元，反复使用。
    plain: Vec<u8>,
}

impl Stream {
    pub fn new(shape: Shape, key: &Key) -> Self {
        Stream {
            shape,
            writer: Writer::new(key),
            index: 0,
            plain: Vec::new(),
        }
    }

    /// 流开头的配置记录。
    pub fn configuration(&mut self, wire: &mut BytesMut) {
        // avcC：版本 1，长度前缀 4 字节，一个序列参数集，一个图像参数集。
        let mut record = vec![1, 0x64, 0x00, 0x28, 0xFF, 0xE1];
        record.put_u16(SEQUENCE_SET.len() as u16);
        record.extend_from_slice(SEQUENCE_SET);
        record.push(1);
        record.put_u16(PICTURE_SET.len() as u16);
        record.extend_from_slice(PICTURE_SET);
        self.writer
            .plain(1, &record, wire)
            .expect("配置记录远小于记录的上限");
    }

    /// 把下一帧封装为一条加密的记录，追加到 `wire`。返回该帧的各个 NAL 单元中车机应当收到的部分。
    pub fn frame(&mut self, wire: &mut BytesMut) -> Vec<Vec<u8>> {
        let keyframe = self.shape.is_keyframe(self.index);
        let mut picture = vec![if keyframe {
            KEY_PICTURE
        } else {
            ORDINARY_PICTURE
        }];
        let size = self.shape.picture_bytes(self.index);
        picture.extend((0..size).map(|offset| (offset % 255) as u8 + 1));
        let mut units = Vec::new();
        if keyframe {
            units.extend([
                SEQUENCE_SET.to_vec(),
                PICTURE_SET.to_vec(),
                SUPPLEMENTAL.to_vec(),
            ]);
        }
        units.push(picture);

        self.plain.clear();
        for unit in &units {
            self.plain.put_u32(unit.len() as u32);
            self.plain.extend_from_slice(unit);
        }
        self.writer
            .frame(&self.plain, wire)
            .expect("合成的帧远小于记录的上限");
        self.index += 1;
        units.retain(|unit| unit.as_slice() != SUPPLEMENTAL);
        units
    }
}
