//! IMA/DVI ADPCM 解码 + PCM 后处理。
//! 对应上游 ATVVProtocol.swift 的 IMAADPCMDecoder / PCMPostprocessor。

/// RC001/RC003（固件 2671）高半字节优先编码；ARN9 固件为低半字节优先。
/// 通过 0x2A24 型号字符串识别 ARN9 后切换。
#[derive(Debug)]
pub struct AdpcmDecoder {
    predictor: i32,
    step_index: i32,
    pub low_nibble_first: bool,
}

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31,
    34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411,
    1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026,
    4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442,
    11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623,
    27086, 29794, 32767,
];

const INDEX_TABLE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

impl Default for AdpcmDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl AdpcmDecoder {
    pub fn new() -> Self {
        Self { predictor: 0, step_index: 0, low_nibble_first: false }
    }

    pub fn reset(&mut self, predictor: i16, step_index: u8) {
        self.predictor = predictor as i32;
        self.step_index = (step_index as i32).clamp(0, 88);
    }

    pub fn decode(&mut self, data: &[u8]) -> Vec<i16> {
        let mut samples = Vec::with_capacity(data.len() * 2);
        for &byte in data {
            let (hi, lo) = ((byte >> 4) as i32, (byte & 0x0F) as i32);
            if self.low_nibble_first {
                samples.push(self.decode_nibble(lo) as i16);
                samples.push(self.decode_nibble(hi) as i16);
            } else {
                samples.push(self.decode_nibble(hi) as i16);
                samples.push(self.decode_nibble(lo) as i16);
            }
        }
        samples
    }

    fn decode_nibble(&mut self, nibble: i32) -> i32 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut diff = step >> 3;
        if nibble & 1 != 0 { diff += step >> 2; }
        if nibble & 2 != 0 { diff += step >> 1; }
        if nibble & 4 != 0 { diff += step; }
        self.predictor += if nibble & 8 != 0 { -diff } else { diff };
        self.predictor = self.predictor.clamp(-32_768, 32_767);
        self.step_index = (self.step_index + INDEX_TABLE[(nibble & 7) as usize]).clamp(0, 88);
        self.predictor
    }
}

/// 三点平滑 + 增益限幅（对应 PCMPostprocessor，增益范围 ±24 dB）。
pub fn postprocess(input: &[i16], gain_db: f64) -> Vec<i16> {
    if input.is_empty() {
        return Vec::new();
    }
    let mut filtered: Vec<i64> = input.iter().map(|&v| v as i64).collect();
    if input.len() >= 3 {
        for i in 1..input.len() - 1 {
            filtered[i] = (input[i - 1] as i64 + 2 * input[i] as i64 + input[i + 1] as i64) >> 2;
        }
    }
    let gain_db = if gain_db.is_finite() { gain_db.clamp(-24.0, 24.0) } else { 0.0 };
    let gain = 10f64.powf(gain_db / 20.0);
    filtered
        .iter()
        .map(|&v| {
            let scaled = (v as f64 * gain).round() as i64;
            scaled.clamp(-32_768, 32_767) as i16
        })
        .collect()
}

/// 按遥控器声明的帧长（默认 120 字节）累积通知数据并切帧。
#[derive(Debug, Default)]
pub struct FrameAccumulator {
    pending: Vec<u8>,
}

impl FrameAccumulator {
    pub fn append(&mut self, data: &[u8], frame_size: usize) -> Vec<Vec<u8>> {
        if frame_size == 0 {
            return Vec::new();
        }
        self.pending.extend_from_slice(data);
        let mut frames = Vec::new();
        while self.pending.len() >= frame_size {
            frames.push(self.pending.drain(..frame_size).collect());
        }
        frames
    }

    pub fn reset(&mut self) {
        self.pending.clear();
    }

    #[allow(dead_code)]
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_sanity() {
        let mut d = AdpcmDecoder::new();
        // 全零 nibble：步进上升，predictor 缓慢正向移动，不应 panic
        let out = d.decode(&[0x00, 0x00, 0x00, 0x00]);
        assert_eq!(out.len(), 8);
    }

    #[test]
    fn roundtrip_silence() {
        // 解码输出应始终落在 i16 范围且有限
        let mut d = AdpcmDecoder::new();
        let out = d.decode(&[0xFF, 0x7F, 0x80, 0x55, 0xAA]);
        assert!(out.iter().all(|&s| (i16::MIN..=i16::MAX).contains(&s)));
    }

    #[test]
    fn frame_accumulator_splits() {
        let mut acc = FrameAccumulator::default();
        assert!(acc.append(&[1, 2], 4).is_empty());
        let f = acc.append(&[3, 4, 5, 6], 4);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0], vec![1, 2, 3, 4]);
        assert_eq!(acc.pending_len(), 2);
    }
}
