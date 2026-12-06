use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const VERSION: u16 = 1;
pub const MAX_FRAMES: usize = 120;
pub const MAX_EDGE: u32 = 512;
pub const MAX_FRAME_BASE64_BYTES: usize = 2_000_000;
pub const MAX_TOTAL_BASE64_BYTES: usize = 24_000_000;
const MAX_JPEG_BYTES: usize = MAX_FRAME_BASE64_BYTES / 4 * 3;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureLimits {
    pub max_frames: usize,
    pub max_width: u32,
    pub max_height: u32,
    pub max_frame_bytes: usize,
    pub max_total_bytes: usize,
}

impl Default for CaptureLimits {
    fn default() -> Self {
        Self {
            max_frames: MAX_FRAMES,
            max_width: MAX_EDGE,
            max_height: MAX_EDGE,
            max_frame_bytes: MAX_FRAME_BASE64_BYTES,
            max_total_bytes: MAX_TOTAL_BASE64_BYTES,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "command", rename_all = "camelCase")]
pub enum CaptureCommand {
    BeginCapture { limits: CaptureLimits },
    CaptureFrame { position: f64 },
    RestoreCapture,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureEnvelope {
    pub version: u16,
    pub session: String,
    pub request_id: String,
    pub sequence: u64,
    #[serde(flatten)]
    pub command: CaptureCommand,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureReply {
    pub version: u16,
    pub session: String,
    pub request_id: String,
    pub sequence: u64,
    #[serde(flatten)]
    pub result: CaptureResult,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "result", rename_all = "camelCase")]
pub enum CaptureResult {
    Begun(CaptureMetadata),
    Frame(CapturedFrame),
    Restored(RestoredCapture),
    Failed { error: String },
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct CaptureMetadata {
    pub duration: f64,
    pub position: f64,
    pub paused: bool,
}

#[derive(Debug, Deserialize)]
pub struct CapturedFrame {
    pub position: f64,
    pub width: u32,
    pub height: u32,
    pub b64: String,
}

#[derive(Debug, Deserialize)]
pub struct RestoredCapture {
    pub position: f64,
    pub paused: bool,
}

pub struct CaptureTransaction {
    session: String,
    request_id: String,
    sequence: u64,
}

impl CaptureTransaction {
    pub fn new(session: &str) -> Result<Self> {
        ensure!(
            !session.is_empty() && session.len() <= 64,
            "抽帧播放会话无效"
        );
        Ok(Self {
            session: session.into(),
            request_id: uuid::Uuid::new_v4().to_string(),
            sequence: 0,
        })
    }

    pub fn command(&mut self, command: CaptureCommand) -> Result<CaptureEnvelope> {
        if let CaptureCommand::CaptureFrame { position } = command {
            ensure!(position.is_finite() && position >= 0.0, "抽帧时间无效");
        }
        ensure!(self.sequence < MAX_SEQUENCE, "抽帧命令序号已耗尽");
        self.sequence += 1;
        Ok(CaptureEnvelope {
            version: VERSION,
            session: self.session.clone(),
            request_id: self.request_id.clone(),
            sequence: self.sequence,
            command,
        })
    }
}

impl CaptureEnvelope {
    pub fn validate_reply(&self, reply: CaptureReply) -> Result<CaptureResult> {
        ensure!(reply.version == VERSION, "抽帧响应版本无效");
        ensure!(reply.session == self.session, "抽帧响应播放会话不匹配");
        ensure!(reply.request_id == self.request_id, "抽帧响应请求不匹配");
        ensure!(reply.sequence == self.sequence, "抽帧响应序号不匹配");
        match &reply.result {
            CaptureResult::Failed { error } => {
                ensure!(error.len() <= 8192, "抽帧错误内容过大");
                bail!("抽帧桥失败：{error}");
            }
            CaptureResult::Begun(metadata) => {
                ensure!(
                    matches!(self.command, CaptureCommand::BeginCapture { .. }),
                    "抽帧响应类型不匹配"
                );
                ensure!(
                    metadata.duration.is_finite()
                        && metadata.duration > 1.0
                        && metadata.position.is_finite()
                        && metadata.position >= 0.0
                        && metadata.position <= metadata.duration,
                    "抽帧视频时间轴无效"
                );
            }
            CaptureResult::Frame(_) => ensure!(
                matches!(self.command, CaptureCommand::CaptureFrame { .. }),
                "抽帧响应类型不匹配"
            ),
            CaptureResult::Restored(restored) => {
                ensure!(
                    matches!(self.command, CaptureCommand::RestoreCapture),
                    "抽帧响应类型不匹配"
                );
                ensure!(
                    restored.position.is_finite() && restored.position >= 0.0,
                    "恢复播放位置无效"
                );
            }
        }
        Ok(reply.result)
    }
}

impl CaptureMetadata {
    pub fn validate_restored(&self, restored: &RestoredCapture) -> Result<()> {
        ensure!(
            (self.position - restored.position).abs() <= 0.5,
            "抽帧后未恢复原播放位置"
        );
        ensure!(self.paused == restored.paused, "抽帧后未恢复原暂停状态");
        Ok(())
    }
}

pub struct FrameBudget {
    duration: f64,
    frames: usize,
    bytes: usize,
}

impl FrameBudget {
    pub fn new(duration: f64) -> Result<Self> {
        ensure!(duration.is_finite() && duration > 1.0, "抽帧视频时长无效");
        Ok(Self {
            duration,
            frames: 0,
            bytes: 0,
        })
    }

    pub fn accept(&mut self, frame: CapturedFrame, requested: f64) -> Result<Value> {
        ensure!(self.frames < MAX_FRAMES, "抽帧超过 120 张上限");
        ensure!(
            requested.is_finite()
                && requested >= 0.0
                && requested <= self.duration
                && frame.position.is_finite()
                && frame.position >= 0.0
                && frame.position <= self.duration
                && (frame.position - requested).abs() <= 0.5,
            "抽帧返回了错误的时间点"
        );
        ensure!(
            frame.width > 0
                && frame.width <= MAX_EDGE
                && frame.height > 0
                && frame.height <= MAX_EDGE,
            "抽帧图像尺寸超过 512 像素上限"
        );
        let total = self
            .bytes
            .checked_add(frame.b64.len())
            .context("抽帧总大小溢出")?;
        ensure!(
            total <= MAX_TOTAL_BASE64_BYTES,
            "抽帧总 Base64 数据超过 24 MB 上限"
        );
        let dimensions = validate_jpeg_base64(&frame.b64)?;
        ensure!(
            dimensions == (frame.width, frame.height),
            "抽帧 JPEG 尺寸与响应不匹配"
        );
        self.frames += 1;
        self.bytes = total;
        Ok(json!({"t":frame.position,"b64":frame.b64}))
    }
}

pub(crate) fn validate_jpeg_base64(data: &str) -> Result<(u32, u32)> {
    ensure!(
        !data.is_empty() && data.len() <= MAX_FRAME_BASE64_BYTES,
        "单张抽帧超过 Base64 大小上限"
    );
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .context("抽帧数据不是有效 Base64")?;
    ensure!(bytes.len() <= MAX_JPEG_BYTES, "单张抽帧 JPEG 过大");
    let (width, height) = jpeg_dimensions(&bytes)?;
    ensure!(
        width > 0 && width <= MAX_EDGE && height > 0 && height <= MAX_EDGE,
        "抽帧图像尺寸超过 512 像素上限"
    );
    Ok((width, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    ensure!(
        bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]),
        "抽帧不是 JPEG 图像"
    );
    let mut offset = 2usize;
    while offset < bytes.len() {
        ensure!(bytes[offset] == 0xff, "JPEG 段标记无效");
        while offset < bytes.len() && bytes[offset] == 0xff {
            offset += 1;
        }
        let marker = *bytes.get(offset).context("JPEG 段标记不完整")?;
        offset += 1;
        ensure!(marker != 0xda && marker != 0xd9, "JPEG 缺少图像尺寸");
        if marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        let header = bytes.get(offset..offset + 2).context("JPEG 段长度不完整")?;
        let length = u16::from_be_bytes([header[0], header[1]]) as usize;
        ensure!(length >= 2, "JPEG 段长度无效");
        let end = offset.checked_add(length).context("JPEG 段长度溢出")?;
        let segment = bytes.get(offset..end).context("JPEG 段内容不完整")?;
        if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
            ensure!(segment.len() >= 8, "JPEG 尺寸段不完整");
            let components = usize::from(segment[7]);
            ensure!(
                (1..=4).contains(&components) && length == 8 + 3 * components,
                "JPEG 颜色分量无效"
            );
            return Ok((
                u32::from(u16::from_be_bytes([segment[5], segment[6]])),
                u32::from(u16::from_be_bytes([segment[3], segment[4]])),
            ));
        }
        offset = end;
    }
    bail!("JPEG 缺少图像尺寸")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u16, height: u16) -> CapturedFrame {
        let [wh, wl] = width.to_be_bytes();
        let [hh, hl] = height.to_be_bytes();
        let jpeg = [
            0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, hh, hl, wh, wl, 1, 1, 0x11, 0, 0xff, 0xd9,
        ];
        CapturedFrame {
            position: 2.0,
            width: u32::from(width),
            height: u32::from(height),
            b64: base64::engine::general_purpose::STANDARD.encode(jpeg),
        }
    }

    fn reply(command: &CaptureEnvelope) -> Value {
        json!({"version":command.version,"session":command.session,"requestId":command.request_id,"sequence":command.sequence,"result":"begun","duration":100.0,"position":3.0,"paused":false})
    }

    #[test]
    fn protocol_rejects_wrong_version_session_request_sequence_and_result() {
        let mut transaction = CaptureTransaction::new("active").unwrap();
        let command = transaction
            .command(CaptureCommand::BeginCapture {
                limits: CaptureLimits::default(),
            })
            .unwrap();
        for (key, value) in [
            ("version", json!(2)),
            ("session", json!("old")),
            ("requestId", json!("other")),
            ("sequence", json!(0)),
            ("result", json!("restored")),
        ] {
            let mut invalid = reply(&command);
            invalid[key] = value;
            assert!(
                command
                    .validate_reply(serde_json::from_value(invalid).unwrap())
                    .is_err()
            );
        }
        assert!(matches!(
            command
                .validate_reply(serde_json::from_value(reply(&command)).unwrap())
                .unwrap(),
            CaptureResult::Begun(_)
        ));
    }

    #[test]
    fn transaction_sequences_increase_and_invalid_positions_do_not_consume_one() {
        assert!(CaptureTransaction::new("").is_err());
        let mut transaction = CaptureTransaction::new("active").unwrap();
        let first = transaction
            .command(CaptureCommand::BeginCapture {
                limits: CaptureLimits::default(),
            })
            .unwrap();
        assert!(
            transaction
                .command(CaptureCommand::CaptureFrame { position: f64::NAN })
                .is_err()
        );
        let second = transaction.command(CaptureCommand::RestoreCapture).unwrap();
        assert_eq!(first.request_id, second.request_id);
        assert_eq!(second.sequence, first.sequence + 1);
    }

    #[test]
    fn frame_budget_validates_actual_jpeg_dimensions_and_timestamp() {
        let mut budget = FrameBudget::new(100.0).unwrap();
        assert!(budget.accept(frame(512, 288), 2.0).is_ok());
        let mut wrong = frame(512, 288);
        wrong.width = 511;
        assert!(budget.accept(wrong, 2.0).is_err());
        assert!(budget.accept(frame(513, 288), 2.0).is_err());
        assert!(budget.accept(frame(512, 288), 20.0).is_err());
        assert_eq!(budget.frames, 1);
    }

    #[test]
    fn malformed_base64_and_jpeg_are_rejected_without_mutating_budget() {
        let mut budget = FrameBudget::new(100.0).unwrap();
        for bytes in [
            vec![0xff, 0xd8, 0xff, 0xc0, 0xff, 0xff, 0xff, 0xd9],
            vec![0xff, 0xd8, 0xff, 0xda, 0, 2, 0xff, 0xd9],
            b"not an image".to_vec(),
        ] {
            let mut invalid = frame(512, 288);
            invalid.b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            assert!(budget.accept(invalid, 2.0).is_err());
        }
        let mut invalid = frame(512, 288);
        invalid.b64 = "!".repeat(80);
        assert!(budget.accept(invalid, 2.0).is_err());
        assert_eq!((budget.frames, budget.bytes), (0, 0));
    }

    #[test]
    fn frame_count_single_frame_and_aggregate_limits_are_enforced() {
        let mut budget = FrameBudget::new(100.0).unwrap();
        let mut huge = frame(512, 288);
        huge.b64 = "A".repeat(MAX_FRAME_BASE64_BYTES + 1);
        assert!(budget.accept(huge, 2.0).is_err());
        budget.frames = MAX_FRAMES;
        assert!(budget.accept(frame(512, 288), 2.0).is_err());
        budget.frames = 0;
        budget.bytes = MAX_TOTAL_BASE64_BYTES;
        assert!(budget.accept(frame(512, 288), 2.0).is_err());
        assert_eq!((budget.frames, budget.bytes), (0, MAX_TOTAL_BASE64_BYTES));
    }

    #[test]
    fn restoration_requires_the_original_position_and_pause_state() {
        let metadata = CaptureMetadata {
            duration: 100.0,
            position: 37.0,
            paused: false,
        };
        assert!(
            metadata
                .validate_restored(&RestoredCapture {
                    position: 37.1,
                    paused: false
                })
                .is_ok()
        );
        assert!(
            metadata
                .validate_restored(&RestoredCapture {
                    position: 80.0,
                    paused: false
                })
                .is_err()
        );
        assert!(
            metadata
                .validate_restored(&RestoredCapture {
                    position: 37.0,
                    paused: true
                })
                .is_err()
        );
    }
}
