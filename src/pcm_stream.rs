//! 连续 PCM 流：一条绝对采样网格上的多相重采样。
//!
//! 上游 `recognition_groups.py:ContinuousPCM` 的移植。采集侧每次交上来的块长度
//! 由调度决定（125 ms、250 ms、断流重连后的任意长度），而重采样必须是**同一张
//! 网格**上的运算：块边界既不能补零、也不能重新起相位，否则同一个字在不同拍里
//! 会落到不同的频点、算出不同的哈希，投票就永远凑不到一起。
//!
//! 采集链路接入是下一阶段的事：把它直接塞进 `analyze` 会让离线基准从 0 个错拍
//! 变成 5 个（`tests/fixture.rs`），因为参考侧仍是「按录音起点批处理重采样」，
//! 查询侧一旦换成连续网格，两边的相位口径就不再一致。正确做法是参考准备与
//! 查询一起换（见 `docs/upstream-port.md` 阶段 2）。
#![allow(dead_code)]

//! 两条约定（与上游逐字一致）：
//!
//! 1. 左侧保留足够的上下文，右侧那段还没到的 FIR 边缘推迟到样本真正到达再算；
//! 2. 保留的尾部长度按 `down` 的整数倍推进，`base` 因此永远是 `down` 的倍数，
//!    抽头相位在跨块时不会漂。

/// 一段连续的输入，按需降到目标率。
///
/// `received` / `emitted` 都以**各自那一侧的采样**计数：前者是喂进来的输入样本数，
/// 后者是已经吐出去的目标样本数。`lag` 就是「还有多少秒的输入没被算出来」。
pub struct ContinuousPcm {
    from: u32,
    to: u32,
    up: u64,
    down: u64,
    guard: i64,
    taps: std::sync::Arc<Vec<(isize, Vec<f32>)>>,
    base: i64,
    received: i64,
    emitted: i64,
    tail: Vec<f32>,
}

impl ContinuousPcm {
    pub fn new(from: u32, to: u32) -> Self {
        assert!(from > 0 && to > 0, "invalid sample rate");
        let (up, down) = crate::fingerprint::ratio(from, to);
        let guard = (10 * up.max(down) + up - 1) / up + 2;
        Self {
            from,
            to,
            up,
            down,
            guard: guard as i64,
            taps: crate::fingerprint::filter(from, to),
            base: 0,
            received: 0,
            emitted: 0,
            tail: Vec::new(),
        }
    }

    /// 推入下一块输入样本，返回这次能确定下来的目标样本。
    ///
    /// 返回的是**这一块新产出**的那一段（可能是空的），不重复吐旧数据。
    pub fn push(&mut self, pcm: &[f32]) -> Vec<f32> {
        if self.up == self.down {
            // 同率：不滤波、不延迟，原样穿过。
            self.received += pcm.len() as i64;
            self.emitted += pcm.len() as i64;
            return pcm.to_vec();
        }
        let mut buffer = std::mem::take(&mut self.tail);
        buffer.extend_from_slice(pcm);
        self.received += pcm.len() as i64;
        // 右侧留 guard 个输入样本的余量：那一段的 FIR 还需要后面的样本。
        let stop = (self.received - self.guard) * self.up as i64 / self.down as i64;
        if stop <= self.emitted {
            self.tail = buffer;
            return Vec::new();
        }
        let origin = self.base * self.up as i64 / self.down as i64;
        let local = self.resample(&buffer, (stop - origin) as usize);
        let started = (self.emitted - origin) as usize;
        let output = local[started..].to_vec();
        self.emitted = stop;
        // 尾部只留还在用的上下文；长度是 down 的整数倍，相位因此守恒。
        let keep = (stop * self.down as i64 / self.up as i64 - self.guard).max(0)
            / self.down as i64
            * self.down as i64;
        self.tail = buffer[(keep - self.base) as usize..].to_vec();
        self.base = keep;
        output
    }

    /// 还没吐出来的输入有多少秒。
    pub fn lag(&self) -> f64 {
        (self.received as f64 / f64::from(self.from) - self.emitted as f64 / f64::from(self.to))
            .max(0.0)
    }

    /// 已经推出的目标样本总数（绝对计数，不随内部缓冲增长变化）。
    #[cfg(test)]
    pub fn emitted(&self) -> i64 {
        self.emitted
    }

    fn resample(&self, input: &[f32], count: usize) -> Vec<f32> {
        let origin = self.base * self.up as i64 / self.down as i64;
        let up = self.up as i64;
        let down = self.down as i64;
        let time = origin * down;
        let mut position = time / up;
        let mut phase = time % up;
        let step_phase = down % up;
        let step_position = down / up;
        let input_len = input.len() as i64;
        let mut output = Vec::with_capacity(count);
        for _ in 0..count {
            let (first, weights) = &self.taps[phase as usize];
            let start = position + *first as i64;
            let at = start - self.base;
            let value = if at >= 0 && at + weights.len() as i64 <= input_len {
                let source = &input[at as usize..at as usize + weights.len()];
                source
                    .iter()
                    .zip(weights.iter())
                    .map(|(sample, weight)| sample * weight)
                    .sum()
            } else {
                weights
                    .iter()
                    .enumerate()
                    .map(|(index, weight)| {
                        let at = start + index as i64 - self.base;
                        input
                            .get(at as usize)
                            .copied()
                            .filter(|_| at >= 0)
                            .unwrap_or(0.0)
                            * weight
                    })
                    .sum()
            };
            output.push(value);
            phase += step_phase;
            position += step_position;
            if phase >= up {
                phase -= up;
                position += 1;
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, seconds: f64, hz: f64) -> Vec<f32> {
        let count = (f64::from(rate) * seconds) as usize;
        (0..count)
            .map(|index| (std::f64::consts::TAU * hz * index as f64 / f64::from(rate)).sin() as f32)
            .collect()
    }

    #[test]
    fn a_rate_that_matches_the_target_passes_straight_through() {
        let mut stream = ContinuousPcm::new(11_025, 11_025);
        let input = sine(11_025, 0.25, 440.0);
        assert_eq!(stream.push(&input), input);
        assert_eq!(stream.emitted(), input.len() as i64);
        assert_eq!(stream.lag(), 0.0);
    }

    #[test]
    fn chunk_size_does_not_change_a_single_output_sample() {
        let input = sine(48_000, 1.0, 1000.0);
        let mut whole = ContinuousPcm::new(48_000, 11_025);
        let reference = whole.push(&input);
        // 137 是故意选的：和 up/down 都不成整数比，逼出跨块的相位问题。
        let mut chunks = ContinuousPcm::new(48_000, 11_025);
        let mut streamed = Vec::new();
        for chunk in input.chunks(137) {
            streamed.extend(chunks.push(chunk));
        }
        assert_eq!(reference.len(), streamed.len());
        for (index, (a, b)) in reference.iter().zip(streamed.iter()).enumerate() {
            assert!(
                (a - b).abs() < 1e-6,
                "sample {index} differs across chunk boundaries: {a} vs {b}"
            );
        }
    }

    #[test]
    fn a_streamed_resample_agrees_with_the_batch_one() {
        // 与 `fingerprint::resample` 对照：同一条信号，一边整段算、一边分块流式算，
        // 稳定段里必须一模一样（边缘那几个样本允许差，因为批处理在两头补零）。
        let input = sine(48_000, 1.0, 1000.0);
        let batch = crate::fingerprint::resample(&input, 48_000, 11_025);
        let mut stream = ContinuousPcm::new(48_000, 11_025);
        let mut streamed = Vec::new();
        for chunk in input.chunks(997) {
            streamed.extend(stream.push(chunk));
        }
        assert!(streamed.len() > batch.len() - 32, "stream lost samples");
        let mut worst = 0f32;
        for index in 8..batch.len().min(streamed.len()) - 8 {
            worst = worst.max((batch[index] - streamed[index]).abs());
        }
        assert!(
            worst < 1e-5,
            "streamed resample drifted from batch: {worst}"
        );
    }

    #[test]
    fn the_guard_delays_the_right_edge_instead_of_zero_padding_it() {
        // 常数信号最诚实：补零会在每一块的接缝处留下一个坑。
        let mut stream = ContinuousPcm::new(48_000, 11_025);
        let mut output = Vec::new();
        for _ in 0..8 {
            output.extend(stream.push(&[1.0; 1000]));
        }
        assert!(stream.lag() > 0.0, "no lookahead was held back");
        // 前几个样本还在滤波器建立阶段，之后必须稳稳是 1。
        for sample in &output[8..] {
            assert!(
                (sample - 1.0).abs() < 2e-3,
                "a seam leaked into the stream: {sample}"
            );
        }
    }

    #[test]
    fn the_lag_stays_bounded_while_the_stream_runs() {
        let mut stream = ContinuousPcm::new(44_100, 11_025);
        let mut total = 0;
        for _ in 0..40 {
            total += stream.push(&[0.25; 441]).len();
        }
        // 每 10 ms 交一块，跑了 400 ms：滞后应该在几十毫秒量级，不该累积。
        assert!(stream.lag() < 0.02, "lag drifted: {}", stream.lag());
        assert!(
            (total as f64 - stream.emitted() as f64).abs() < 1.0,
            "emitted accounting lost samples"
        );
    }
}
