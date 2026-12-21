//! 用例中的声音：一段正弦波，以及对一段声音中该正弦分量的测量。
//!
//! 经过有损编解码的声音无法逐字节核对。编码之前是正弦波的声音，解码之后仍然是振幅相同的同一个正弦波，
//! 其余的成分只占能量的很小一部分：用例据此判断声音是否如实送达。
//!
//! 仿真中的声音连续不断，整段核对（[`is_tone`]）。按真实的时钟送达的声音可能有间断：送出的一方一时未被调度，
//! 接收的一方垫入静音或略过若干采样，其后的相位随之错开。这样的声音分段核对（[`mostly_tone`]）。

use std::f32::consts::TAU;

/// 正弦波的频率，以赫兹计。
pub const FREQUENCY: u32 = 440;
/// [`tone`] 给出的正弦波的振幅：满幅的一半。
pub const AMPLITUDE: f64 = 16384.0;
/// [`mostly_tone`] 核对时每一段的时长，以毫秒计：正弦波在其中恰有整数个周期。
pub const SPAN_MS: u32 = 50;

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

/// 各个采样是否为 [`tone`] 给出的正弦波：振幅与之相差不到百分之五，其余的成分占能量不到百分之二。
fn like(samples: &[i16], sample_rate: u32) -> bool {
    let (amplitude, share) = measured(samples, sample_rate);
    share > 0.98 && (0.95..1.05).contains(&(amplitude / AMPLITUDE))
}

/// 一段声音中第 `which` 个声道略去开头的五分之二之后的各个采样：开头是编解码器尚未稳定的部分，不计入。
fn settled(sound: &[u8], channels: u8, which: u8) -> Vec<i16> {
    let mut samples = channel(sound, channels, which);
    samples.drain(..samples.len() * 2 / 5);
    samples
}

/// 一段声音是否为 [`tone`] 给出的正弦波，每个声道均如此：振幅与之相差不到百分之五，其余的成分占能量不到
/// 百分之二。开头的五分之二是编解码器尚未稳定的部分，不计入。
pub fn is_tone(sound: &[u8], sample_rate: u32, channels: u8) -> bool {
    (0..channels).all(|which| like(&settled(sound, channels, which), sample_rate))
}

/// 各个采样与频率为 [`FREQUENCY`] 的正弦波的拟合：拟合所得的振幅，以及它在这些采样的能量中所占的比例。
/// 各个采样不必恰为整数个周期。无从拟合（采样过少或全部为零）时二者均为零。
pub fn fitted(samples: &[i16], sample_rate: u32) -> (f64, f64) {
    // 最小二乘：采样写成余弦与正弦两个分量之和，解两个未知数的方程组。
    let (mut cc, mut cs, mut ss) = (0.0, 0.0, 0.0);
    let (mut yc, mut ys, mut energy) = (0.0, 0.0, 0.0);
    for (frame, sample) in samples.iter().enumerate() {
        let (sine, cosine) = phase(sample_rate, frame);
        let sample = f64::from(*sample);
        cc += cosine * cosine;
        cs += cosine * sine;
        ss += sine * sine;
        yc += sample * cosine;
        ys += sample * sine;
        energy += sample * sample;
    }
    let determinant = cc * ss - cs * cs;
    if energy == 0.0 || determinant.abs() < 1e-9 {
        return (0.0, 0.0);
    }
    let along = (yc * ss - ys * cs) / determinant;
    let across = (ys * cc - yc * cs) / determinant;
    // 拟合所得的正弦波与各个采样的内积，即它所解释的能量。
    let explained = along * yc + across * ys;
    ((along * along + across * across).sqrt(), explained / energy)
}

/// 各个采样中相连的各段：其间以不少于 `gap` 个为零的采样分隔。分隔处的零不在任何一段之内。
fn runs(samples: &[i16], gap: usize) -> Vec<&[i16]> {
    let mut runs = Vec::new();
    let (mut start, mut zeros) = (0, 0);
    for (at, sample) in samples.iter().enumerate() {
        if *sample != 0 {
            zeros = 0;
            continue;
        }
        zeros += 1;
        if zeros == gap {
            // 该段止于相连的这些零之前。
            runs.push(samples.get(start..at + 1 - gap).unwrap_or_default());
        }
        if zeros >= gap {
            start = at + 1;
        }
    }
    runs.push(samples.get(start..).unwrap_or_default());
    runs.retain(|run| !run.is_empty());
    runs
}

/// 一段按真实的时钟送达的声音是否为 [`tone`] 给出的正弦波，每个声道均如此。
///
/// 垫入的静音（相连的不少于一毫秒的零）把声音分为相连的各段，静音不计；每一段再按 [`SPAN_MS`] 分为各小段，
/// 各小段单独与正弦波拟合，标准同 [`is_tone`]，不足 [`SPAN_MS`] 的五分之一的不计。是该正弦波的各小段
/// 须占四分之三以上，合计不少于半秒：间断所在的一小段、开头编解码器尚未稳定的一两小段不是正弦波，
/// 其余各小段不受它们影响。
pub fn mostly_tone(sound: &[u8], sample_rate: u32, channels: u8) -> bool {
    let span = (sample_rate * SPAN_MS / 1000) as usize;
    let gap = (sample_rate / 1000) as usize;
    (0..channels).all(|which| {
        let samples = channel(sound, channels, which);
        let (mut good, mut all) = (0, 0);
        for run in runs(&samples, gap.max(1)) {
            for span in run
                .chunks(span.max(1))
                .filter(|part| part.len() >= span / 5)
            {
                let (amplitude, share) = fitted(span, sample_rate);
                all += span.len();
                if share > 0.98 && (0.95..1.05).contains(&(amplitude / AMPLITUDE)) {
                    good += span.len();
                }
            }
        }
        good * 2 >= sample_rate as usize && good * 4 >= all * 3
    })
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

    #[test]
    fn each_sample_of_the_tone_is_the_sine_rounded_to_the_nearest() {
        // 正弦另由周数的小数部分以单精度算出：采样与之相差不到半个最低位，另计单精度运算的误差。
        for rate in [8_000u32, 16_000, 48_000] {
            let samples = channel(&tone(rate, 1, 0, rate as usize), 1, 0);
            for (frame, sample) in samples.into_iter().enumerate() {
                let turns = frame as f64 * f64::from(FREQUENCY) / f64::from(rate);
                let sine = AMPLITUDE * f64::from((TAU * turns.fract() as f32).sin());
                let off = (f64::from(sample) - sine).abs();
                assert!(off < 0.53, "第 {frame} 个采样：{sample} 与 {sine}");
            }
        }
    }

    #[test]
    #[should_panic]
    fn a_sound_that_is_not_whole_samples_cannot_be_split_into_channels() {
        channel(&[1, 2, 3], 1, 0);
    }

    #[test]
    #[should_panic]
    fn a_sound_that_is_not_whole_frames_cannot_be_split_into_channels() {
        channel(&[0; 6], 2, 0);
    }

    #[test]
    fn exactly_the_first_two_fifths_are_left_out_of_the_whole_check() {
        let rate = 16_000;
        // 开头是另一种响亮的声音，其后是正弦波，共 3200 个采样：略去的是前 1280 个。
        let sound = |other: usize| -> Vec<u8> {
            let loud = (0..other).map(|at| if at / 8 % 2 == 0 { 30_000i16 } else { -30_000 });
            let loud: Vec<u8> = loud.flat_map(i16::to_le_bytes).collect();
            [loud, tone(rate, 1, other, 3_200 - other)].concat()
        };
        assert!(is_tone(&sound(1_280), rate, 1));
        assert!(!is_tone(&sound(1_300), rate, 1));
    }

    #[test]
    fn a_fit_does_not_need_whole_periods() {
        let rate = 16_000;
        // 任意一处起、不足一个周期到若干周期的各段，拟合所得均是该正弦波。
        for (from, frames) in [(0, 30), (7, 55), (123, 160), (9_999, 801), (5, 3_201)] {
            let samples = channel(&tone(rate, 1, from, frames), 1, 0);
            let (amplitude, share) = fitted(&samples, rate);
            assert!(
                (amplitude / AMPLITUDE - 1.0).abs() < 0.001,
                "{frames}：{amplitude}"
            );
            assert!((0.999..1.001).contains(&share), "{frames}：{share}");
        }
        // 无从拟合的各种情形。
        assert_eq!(fitted(&[], rate), (0.0, 0.0));
        assert_eq!(fitted(&[0; 100], rate), (0.0, 0.0));
        assert_eq!(fitted(&[5], rate), (0.0, 0.0));
        // 另一种声音：拟合所得只解释其中很小的一部分。
        let square: Vec<i16> = (0..800)
            .map(|at| if at / 8 % 2 == 0 { 8_000 } else { -8_000 })
            .collect();
        assert!(fitted(&square, rate).1 < 0.1);
    }

    #[test]
    fn a_sound_is_split_where_silence_was_padded() {
        let lengths = |samples: &[i16], gap| -> Vec<usize> {
            runs(samples, gap).iter().map(|run| run.len()).collect()
        };
        // 不少于 3 个相连的零才是分隔；分隔处的零不属于任何一段。
        let sound = [1, 2, 0, 0, 3, 0, 0, 0, 4, 5, 0, 0, 0, 0, 0, 6];
        assert_eq!(lengths(&sound, 3), [5, 2, 1]);
        assert_eq!(runs(&sound, 3)[0], [1, 2, 0, 0, 3]);
        assert_eq!(lengths(&sound, 2), [2, 1, 2, 1]);
        assert_eq!(lengths(&sound, 6), [16]);
        // 开头与末尾的零；全部为零；没有采样。
        assert_eq!(lengths(&[0, 0, 0, 7, 8, 0, 0, 0], 3), [2]);
        assert_eq!(lengths(&[0, 0, 7, 8, 0, 0], 3), [6]);
        assert_eq!(lengths(&[0; 9], 3), Vec::<usize>::new());
        assert_eq!(lengths(&[], 3), Vec::<usize>::new());
    }

    #[test]
    fn a_tone_with_gaps_is_still_mostly_the_tone() {
        let rate = 16_000;
        let span = (rate * SPAN_MS / 1000) as usize;
        assert_eq!((SPAN_MS, span), (50, 800));
        let whole = tone(rate, 1, 0, 5 * rate as usize);
        assert!(mostly_tone(&whole, rate, 1) && is_tone(&whole, rate, 1));

        // 其间三次间断：垫入一段静音、略过若干采样、重复若干采样。整段核对不再通过，分段核对通过。
        let piece = |from: usize, frames: usize| tone(rate, 1, from, frames);
        let silence = |frames: usize| vec![0; 2 * frames];
        let broken = [
            piece(0, 40_000),
            silence(1_234),
            piece(40_000, 9_000),
            piece(49_777, 10_000),
            piece(59_000, 21_000),
        ]
        .concat();
        assert!(!is_tone(&broken, rate, 1));
        assert!(mostly_tone(&broken, rate, 1));
        // 垫入的静音再长、再多也不计：每 20 毫秒的声音之后垫入 7 毫秒的静音。
        let padded = [piece(0, 40_000), silence(80_000), piece(40_000, 40_000)].concat();
        assert!(mostly_tone(&padded, rate, 1));
        let starved: Vec<u8> = (0..400)
            .flat_map(|index| [piece(index * 320, 320), silence(112)].concat())
            .collect();
        assert!(!is_tone(&starved, rate, 1));
        assert!(mostly_tone(&starved, rate, 1));

        // 没有静音相隔的间断遍布各处：不是该正弦波。
        let shredded: Vec<u8> = (0..200)
            .flat_map(|index| piece(index * 1_000, 500))
            .collect();
        assert!(!mostly_tone(&shredded, rate, 1));
        // 是正弦波的部分须占四分之三以上。
        let square = |frames: usize| -> Vec<u8> {
            let samples = (0..frames).map(|at| if at / 8 % 2 == 0 { 8_000i16 } else { -8_000 });
            samples.flat_map(i16::to_le_bytes).collect()
        };
        let half = [piece(0, 48_000), square(48_000)].concat();
        assert!(!mostly_tone(&half, rate, 1));
        let most = [piece(0, 36_000), square(12_000)].concat();
        assert!(mostly_tone(&most, rate, 1));
        let fewer = [piece(0, 35_200), square(12_800)].concat();
        assert!(!mostly_tone(&fewer, rate, 1));
        // 开头尚未稳定的一两小段不妨碍其余的部分。
        let late = [square(1_600), piece(0, 16_000)].concat();
        assert!(mostly_tone(&late, rate, 1));

        // 合计须不少于半秒。
        let enough = piece(0, rate as usize / 2);
        assert!(mostly_tone(&enough, rate, 1));
        let short = piece(0, rate as usize / 2 - 1);
        assert!(!mostly_tone(&short, rate, 1));
        // 不足十毫秒的各段不计：每段恰为十毫秒的正弦波计入，少一个采样即不计。其间是静音。
        let slivers = |frames: usize| -> Vec<u8> {
            let pieces = (0..1_000).map(|index| [piece(index * frames, frames), silence(16)]);
            pieces.flatten().flatten().collect()
        };
        assert!(mostly_tone(&slivers(160), rate, 1));
        assert!(!mostly_tone(&slivers(159), rate, 1));
        // 相连的零不足一毫秒时不是垫入的静音：其前后相位错开的声音仍是相连的一段，其中的各小段不是正弦波。
        let holes = |zeros: usize| -> Vec<u8> {
            let pieces = (0..400).map(|index| [piece(index * 320, 320), silence(zeros)]);
            pieces.flatten().flatten().collect()
        };
        assert!(mostly_tone(&holes(16), rate, 1));
        assert!(!mostly_tone(&holes(15), rate, 1));
        // 静音、振幅不符、频率不符的声音均不是。
        assert!(!mostly_tone(&silence(80_000), rate, 1));
        let quiet: Vec<u8> = channel(&whole, 1, 0)
            .into_iter()
            .flat_map(|sample| (sample / 2).to_le_bytes())
            .collect();
        assert!(!mostly_tone(&quiet, rate, 1));
        assert!(!mostly_tone(&whole, 24_000, 1));
        // 双声道中只要有一个声道不是。
        let stereo = tone(rate, 2, 0, 5 * rate as usize);
        assert!(mostly_tone(&stereo, rate, 2));
        let lopsided: Vec<u8> = channel(&whole, 1, 0)
            .into_iter()
            .flat_map(|sample| [sample.to_le_bytes(), [0, 0]])
            .flatten()
            .collect();
        assert!(!mostly_tone(&lopsided, rate, 2));
    }
}
