//! 用例中的声音：一段正弦波，以及对一段声音中该正弦分量的测量。
//!
//! 经过有损编解码的声音无法逐字节核对。编码之前是正弦波的声音，解码之后仍然是振幅相同的同一个正弦波，
//! 其余的成分只占能量的很小一部分：用例据此判断声音是否如实送达。

use std::f32::consts::TAU;

/// 正弦波的频率，以赫兹计。
pub const FREQUENCY: u32 = 440;
/// [`tone`] 给出的正弦波的振幅：满幅的一半。
pub const AMPLITUDE: f64 = 16384.0;

/// 第 `frame` 个采样帧处相位的正弦与余弦。
fn phase(sample_rate: u32, frame: usize) -> (f64, f64) {
    // 相位按整数取不足一周的部分之后再换算为角度：帧数很大时不损失精度。
    let part = (frame as u64 * u64::from(FREQUENCY)) % u64::from(sample_rate);
    let angle = TAU * part as f32 / sample_rate as f32;
    (f64::from(angle.sin()), f64::from(angle.cos()))
}

/// 一段正弦波（16 位、低字节在前、各声道交错，各声道相同）：自第 `from` 个采样帧起的 `frames` 个采样帧。
/// 相邻的两段首尾相接。
pub fn tone(sample_rate: u32, channels: u8, from: usize, frames: usize) -> Vec<u8> {
    let mut sound = Vec::with_capacity(frames * usize::from(channels) * 2);
    for frame in from..from + frames {
        let value = AMPLITUDE * phase(sample_rate, frame).0;
        // 四舍五入：加上符号相同的二分之一之后舍去小数部分。
        let sample = (value + 0.5f64.copysign(value)) as i16;
        for _ in 0..channels {
            sound.extend_from_slice(&sample.to_le_bytes());
        }
    }
    sound
}

/// 一段声音（16 位、低字节在前、各声道交错）中第 `which` 个声道的各个采样。
pub fn channel(sound: &[u8], channels: u8, which: u8) -> Vec<i16> {
    let (pairs, rest) = sound.as_chunks::<2>();
    assert!(rest.is_empty() && pairs.len().is_multiple_of(usize::from(channels)));
    let samples = pairs.iter().map(|pair| i16::from_le_bytes(*pair));
    let samples = samples.skip(usize::from(which));
    samples.step_by(usize::from(channels)).collect()
}

/// 各个采样中频率为 [`FREQUENCY`] 的正弦分量：它的振幅，以及它在这些采样的能量中所占的比例。
/// 全部为零时二者均为零。
pub fn measured(samples: &[i16], sample_rate: u32) -> (f64, f64) {
    let (mut along, mut across, mut energy) = (0.0, 0.0, 0.0);
    for (frame, sample) in samples.iter().enumerate() {
        let (sine, cosine) = phase(sample_rate, frame);
        let sample = f64::from(*sample);
        along += sample * cosine;
        across += sample * sine;
        energy += sample * sample;
    }
    if energy == 0.0 {
        return (0.0, 0.0);
    }
    let count = samples.len() as f64;
    let amplitude = 2.0 * (along * along + across * across).sqrt() / count;
    (amplitude, amplitude * amplitude / 2.0 / (energy / count))
}

/// 一段声音是否为 [`tone`] 给出的正弦波，每个声道均如此：振幅与之相差不到百分之五，其余的成分占能量不到
/// 百分之二。开头的五分之二是编解码器尚未稳定的部分，不计入。
pub fn is_tone(sound: &[u8], sample_rate: u32, channels: u8) -> bool {
    let like = |which: u8| {
        let samples = channel(sound, channels, which);
        let settled = samples.get(samples.len() * 2 / 5..).unwrap_or_default();
        let (amplitude, share) = measured(settled, sample_rate);
        share > 0.98 && (0.95..1.05).contains(&(amplitude / AMPLITUDE))
    };
    (0..channels).all(like)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_is_measured_as_the_sine_it_is() {
        for sample_rate in [8_000, 16_000, 24_000, 44_100, 48_000] {
            for channels in [1, 2] {
                let sound = tone(sample_rate, channels, 0, sample_rate as usize / 5);

                for which in 0..channels {
                    let samples = channel(&sound, channels, which);
                    let (amplitude, share) = measured(&samples, sample_rate);
                    assert!((amplitude / AMPLITUDE - 1.0).abs() < 0.001, "{amplitude}");
                    assert!((0.999..1.001).contains(&share), "{share}");
                }
                assert!(is_tone(&sound, sample_rate, channels));
            }
        }
    }

    #[test]
    fn pieces_of_a_tone_join_into_the_whole() {
        let whole = tone(16_000, 2, 0, 1_000);

        let pieces = [tone(16_000, 2, 0, 333), tone(16_000, 2, 333, 667)].concat();

        assert_eq!(pieces, whole);
        assert_eq!(whole.len(), 4_000);
        // 自零起上升；满幅的一半：最大的采样接近 16384。
        let samples = channel(&whole, 2, 1);
        assert_eq!(samples[0], 0);
        assert!(samples[1] > 2_000 && samples[2] > samples[1]);
        let peak = samples.into_iter().max();
        assert!(peak.is_some_and(|peak| (16_300..=16_384).contains(&peak)));
        // 相隔很远的一段同样是该正弦波：相位不因帧数很大而失准。
        let far = tone(48_000, 1, 1_000_000_007, 9_600);
        assert!(is_tone(&far, 48_000, 1));
    }

    #[test]
    fn other_sounds_are_not_taken_for_the_tone() {
        let rate = 16_000;
        let tone = tone(rate, 1, 0, 3_200);
        let samples = channel(&tone, 1, 0);
        let sound = |change: &dyn Fn(usize, i16) -> i16| -> Vec<u8> {
            let changed = samples.iter().enumerate();
            let changed = changed.map(|(at, sample)| change(at, *sample));
            changed.flat_map(i16::to_le_bytes).collect()
        };

        // 静音；振幅减半；振幅是一倍半；振幅加倍后削顶；每隔一个采样取反；只有开头是正弦波；
        // 只有末尾是正弦波；另有一个 1 kHz 的方波叠加其上。
        let silent = sound(&|_, _| 0);
        let quiet = sound(&|_, sample| sample / 2);
        let louder = sound(&|_, sample| sample + sample / 2);
        let clipped = sound(&|_, sample| sample.saturating_mul(4));
        let mangled = sound(&|at, sample| if at % 2 == 0 { sample } else { -sample });
        let cut = sound(&|at, sample| if at < 2_000 { sample } else { 0 });
        let tail = sound(&|at, sample| if at < 2_560 { 0 } else { sample });
        let mixed = sound(&|at, sample| sample + if at / 8 % 2 == 0 { 8_000 } else { -8_000 });
        for other in [silent, quiet, louder, clipped, mangled, cut, tail, mixed] {
            assert!(!is_tone(&other, rate, 1));
        }
        assert_eq!(measured(&[0; 100], rate), (0.0, 0.0));
        // 另一种采样率之下频率不符。
        assert!(!is_tone(&tone, 24_000, 1));
        // 开头尚未稳定的部分不计入。
        let late = sound(&|at, sample| if at < 1_000 { 0 } else { sample });
        assert!(is_tone(&late, rate, 1));
        // 双声道中只要有一个声道不是。
        let lopsided: Vec<u8> = samples
            .iter()
            .flat_map(|sample| [sample.to_le_bytes(), [0, 0]])
            .flatten()
            .collect();
        assert!(!is_tone(&lopsided, rate, 2));
    }
}
