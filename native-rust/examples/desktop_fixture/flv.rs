use anyhow::{Context, Result, bail, ensure};
use axum::body::Bytes;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

// EvoStream identifies this file as the Big Buck Bunny trailer:
// https://docs.evostream.com/2.0/userguide_samplecontent.html
// (c) copyright 2008, Blender Foundation / www.bigbuckbunny.org
// CC BY 3.0: https://peach.blender.org/about/
// https://creativecommons.org/licenses/by/3.0/
// The fixture repeats the complete trailer twice without transcoding.
pub const SOURCE: &str = "https://docs.evostream.com/sample_content/assets/bun33s.flv";
const MAX_BYTES: usize = 8 * 1024 * 1024;

pub struct Sample {
    pub bytes: Bytes,
    pub duration_ms: u32,
    pub video_frames: usize,
    pub audio_frames: usize,
    pub keyframes: usize,
    pub video_end_ms: u32,
    pub audio_end_ms: u32,
    pub sha256: String,
}

impl Sample {
    pub async fn download(directory: &Path) -> Result<Self> {
        let response = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .build()?
            .get(SOURCE)
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.status().as_u16() == 200,
            "FLV 样本必须完整返回 200"
        );
        let length = response.content_length();
        ensure!(
            length.is_none_or(|length| length <= MAX_BYTES as u64),
            "FLV 样本超过 8 MiB"
        );
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            ensure!(bytes.len() + chunk.len() <= MAX_BYTES, "FLV 样本超过 8 MiB");
            bytes.extend_from_slice(&chunk);
        }
        ensure!(
            length.is_none_or(|length| length == bytes.len() as u64),
            "FLV 样本未完整下载"
        );
        let sample = Self::parse(bytes.into())?;
        std::fs::write(directory.join("big-buck-bunny-trailer.flv"), &sample.bytes)?;
        Ok(sample)
    }

    fn parse(bytes: Bytes) -> Result<Self> {
        ensure!(
            bytes.len() >= 13 && &bytes[..3] == b"FLV" && bytes[3] == 1,
            "FLV 文件头无效"
        );
        ensure!(bytes[4] == 5, "FLV 样本必须同时包含音视频");
        let mut offset = u32::from_be_bytes(bytes[5..9].try_into()?) as usize;
        ensure!(
            offset >= 9 && offset + 4 <= bytes.len(),
            "FLV data offset 越界"
        );
        ensure!(
            bytes[offset..offset + 4] == [0, 0, 0, 0],
            "FLV PreviousTagSize0 无效"
        );
        offset += 4;
        let mut duration = None;
        let mut nal_width = None;
        let mut sample_rate = None;
        let mut video_times = Vec::new();
        let mut audio_times = Vec::new();
        let mut keyframes = 0;
        let mut previous_video_dts = 0;
        let mut previous_audio_dts = 0;
        while offset < bytes.len() {
            ensure!(offset + 15 <= bytes.len(), "FLV tag 被截断");
            let header = &bytes[offset..offset + 11];
            let size = u24(&header[1..4]) as usize;
            let end = offset.checked_add(11 + size).context("FLV tag 长度溢出")?;
            ensure!(end + 4 <= bytes.len(), "FLV payload 被截断");
            ensure!(header[8..11] == [0, 0, 0], "FLV StreamID 必须为零");
            ensure!(
                u32::from_be_bytes(bytes[end..end + 4].try_into()?) as usize == 11 + size,
                "FLV PreviousTagSize 与 tag 不符"
            );
            let payload = &bytes[offset + 11..end];
            let dts = u24(&header[4..7]) | (u32::from(header[7]) << 24);
            match header[0] {
                18 => {
                    let mut metadata = Amf {
                        bytes: payload,
                        offset: 0,
                    };
                    if metadata.value(0)? == "onMetaData" {
                        let fields = metadata.value(0)?;
                        duration = fields["duration"].as_f64().or(duration);
                    }
                }
                9 => {
                    ensure!(
                        payload.len() >= 5 && payload[0] & 15 == 7,
                        "FLV 样本必须使用 AVC/H.264"
                    );
                    match payload[1] {
                        0 => {
                            ensure!(
                                payload.len() >= 12 && payload[5] == 1,
                                "AVC configuration 无效"
                            );
                            nal_width = Some(usize::from((payload[9] & 3) + 1));
                        }
                        1 => {
                            let width = nal_width.context("AVC 数据缺少 configuration")?;
                            let mut position = 5;
                            let mut idr = false;
                            while position < payload.len() {
                                ensure!(position + width <= payload.len(), "AVC NAL 长度被截断");
                                let size = payload[position..position + width]
                                    .iter()
                                    .fold(0usize, |size, byte| (size << 8) | usize::from(*byte));
                                position += width;
                                ensure!(
                                    size > 0 && size <= payload.len() - position,
                                    "AVC NAL 越界"
                                );
                                idr |= payload[position] & 31 == 5;
                                position += size;
                            }
                            ensure!(dts >= previous_video_dts, "AVC DTS 必须单调");
                            previous_video_dts = dts;
                            let composition = ((u24(&payload[2..5]) << 8) as i32) >> 8;
                            let pts = i64::from(dts) + i64::from(composition);
                            ensure!((0..=120_000).contains(&pts), "AVC PTS 超出样本预算");
                            if video_times.is_empty() {
                                ensure!(
                                    payload[0] >> 4 == 1 && idr,
                                    "FLV 首帧必须为独立 IDR 关键帧"
                                );
                            }
                            if payload[0] >> 4 == 1 && idr {
                                keyframes += 1;
                            }
                            video_times.push(pts as u32);
                        }
                        2 => {}
                        _ => bail!("AVC packet type 无效"),
                    }
                }
                8 => {
                    ensure!(
                        payload.len() >= 2 && payload[0] >> 4 == 10,
                        "FLV 样本必须使用 AAC"
                    );
                    match payload[1] {
                        0 => {
                            ensure!(payload.len() >= 4, "AAC configuration 被截断");
                            ensure!(payload[2] >> 3 == 2, "FLV 样本必须使用 AAC-LC");
                            let index = usize::from(((payload[2] & 7) << 1) | (payload[3] >> 7));
                            sample_rate = [
                                96000_u32, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000,
                                12000, 11025, 8000, 7350,
                            ]
                            .get(index)
                            .copied();
                            ensure!(sample_rate.is_some(), "AAC 采样率无效");
                        }
                        1 => {
                            ensure!(
                                sample_rate.is_some() && payload.len() > 2,
                                "AAC 数据缺少 configuration 或 payload"
                            );
                            ensure!(dts >= previous_audio_dts, "AAC DTS 必须单调");
                            previous_audio_dts = dts;
                            audio_times.push(dts);
                        }
                        _ => bail!("AAC packet type 无效"),
                    }
                }
                _ => bail!("FLV 样本包含非预期 tag 类型"),
            }
            offset = end + 4;
        }
        let seconds = duration.context("FLV 缺少 metadata duration")?;
        ensure!(
            seconds.is_finite() && (30.0..=40.0).contains(&seconds),
            "FLV 样本时长偏离公开 33.04 秒预告片"
        );
        let duration_ms = (seconds * 1000.0).round() as u32;
        ensure!(
            video_times.len() >= 100 && audio_times.len() >= 100 && keyframes >= 2,
            "FLV 缺少足够音视频帧或关键帧"
        );
        video_times.sort_unstable();
        video_times.dedup();
        ensure!(video_times.len() >= 2, "FLV 视频时间轴没有前进");
        let mut intervals: Vec<_> = video_times
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect();
        intervals.sort_unstable();
        let video_end = video_times.last().copied().unwrap() + intervals[intervals.len() / 2];
        let audio_end =
            audio_times.last().copied().unwrap() + (1_024_000_u32.div_ceil(sample_rate.unwrap()));
        validate_duration(duration_ms, video_end, audio_end)?;
        ensure!(
            duration_ms.abs_diff(33_040) <= 80,
            "FLV 时长与样本发布值不符"
        );
        Ok(Self {
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            bytes,
            duration_ms,
            video_frames: video_times.len(),
            audio_frames: audio_times.len(),
            keyframes,
            video_end_ms: video_end,
            audio_end_ms: audio_end,
        })
    }
}

fn validate_duration(duration_ms: u32, video_end: u32, audio_end: u32) -> Result<()> {
    // FLV's duration describes the whole presentation; tracks may end at
    // different instants, with the final video frame held while audio finishes.
    ensure!(
        duration_ms.abs_diff(video_end.max(audio_end)) <= 80,
        "FLV metadata 时长与实际 AVC/AAC 时间轴不符：metadata={duration_ms}，video={video_end}，audio={audio_end}"
    );
    Ok(())
}

fn u24(bytes: &[u8]) -> u32 {
    (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2])
}

pub fn byte_range(value: Option<&str>, length: usize) -> Result<Option<(usize, usize)>> {
    ensure!(length > 0, "空文件不支持 Range");
    let Some(value) = value else {
        return Ok(None);
    };
    let (start, end) = value
        .strip_prefix("bytes=")
        .context("Range unit 无效")?
        .split_once('-')
        .context("Range 格式无效")?;
    let (start, end) = if start.is_empty() {
        let count = end.parse::<usize>()?;
        ensure!(count > 0, "Range suffix 必须为正数");
        (length.saturating_sub(count), length - 1)
    } else {
        let start = start.parse::<usize>()?;
        let end = if end.is_empty() {
            length - 1
        } else {
            end.parse::<usize>()?.min(length - 1)
        };
        (start, end)
    };
    ensure!(start <= end && end < length, "Range 越界");
    Ok(Some((start, end)))
}

struct Amf<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl Amf<'_> {
    fn take(&mut self, count: usize) -> Result<&[u8]> {
        let end = self.offset.checked_add(count).context("AMF 长度溢出")?;
        let bytes = self
            .bytes
            .get(self.offset..end)
            .context("AMF metadata 被截断")?;
        self.offset = end;
        Ok(bytes)
    }
    fn string(&mut self) -> Result<String> {
        let length = u16::from_be_bytes(self.take(2)?.try_into()?) as usize;
        Ok(std::str::from_utf8(self.take(length)?)?.to_owned())
    }
    fn value(&mut self, depth: usize) -> Result<serde_json::Value> {
        use serde_json::{Map, Value, json};
        ensure!(depth <= 8, "AMF metadata 嵌套过深");
        let kind = self.take(1)?[0];
        Ok(match kind {
            0 => {
                let value = f64::from_be_bytes(self.take(8)?.try_into()?);
                ensure!(value.is_finite(), "AMF number 无效");
                json!(value)
            }
            1 => json!(self.take(1)?[0] != 0),
            2 => json!(self.string()?),
            3 | 8 => {
                if kind == 8 {
                    self.take(4)?;
                }
                let mut fields = Map::new();
                for _ in 0..10_000 {
                    if self.bytes.get(self.offset..self.offset + 3) == Some(&[0, 0, 9]) {
                        self.offset += 3;
                        return Ok(Value::Object(fields));
                    }
                    let name = self.string()?;
                    let value = self.value(depth + 1)?;
                    ensure!(
                        fields.insert(name, value).is_none(),
                        "AMF metadata 含重复字段"
                    );
                }
                bail!("AMF metadata 字段过多");
            }
            5 | 6 => Value::Null,
            10 => {
                let length = u32::from_be_bytes(self.take(4)?.try_into()?) as usize;
                ensure!(length <= 10_000, "AMF metadata 数组过长");
                let values = (0..length)
                    .map(|_| self.value(depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                Value::Array(values)
            }
            _ => bail!("FLV 样本包含非预期 AMF metadata 类型 {kind}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presentation_duration_uses_the_longest_track_and_rejects_truncation_or_overrun() {
        validate_duration(33_042, 32_480, 33_043).unwrap();
        validate_duration(33_042, 33_043, 32_480).unwrap();
        assert!(validate_duration(33_042, 32_000, 32_000).is_err());
        assert!(validate_duration(33_042, 33_043, 34_000).is_err());
    }

    #[test]
    fn metadata_duration_is_read_from_structured_amf_and_truncation_fails() {
        let mut bytes = vec![8, 0, 0, 0, 1, 0, 8];
        bytes.extend_from_slice(b"duration");
        bytes.push(0);
        bytes.extend_from_slice(&33.04_f64.to_be_bytes());
        bytes.extend_from_slice(&[0, 0, 9]);
        let value = Amf {
            bytes: &bytes,
            offset: 0,
        }
        .value(0)
        .unwrap();
        assert_eq!(value["duration"].as_f64(), Some(33.04));
        assert!(
            Amf {
                bytes: &bytes[..bytes.len() - 1],
                offset: 0
            }
            .value(0)
            .is_err()
        );
    }

    #[test]
    fn truncated_flv_and_header_without_media_cannot_be_served_as_real_sample() {
        assert!(Sample::parse(Bytes::from_static(b"FLV")).is_err());
        assert!(
            Sample::parse(Bytes::from_static(
                b"FLV\x01\x05\x00\x00\x00\x09\x00\x00\x00\x00"
            ))
            .is_err()
        );
    }

    #[test]
    fn flv_ranges_preserve_exact_offsets_and_reject_invalid_ranges() {
        assert_eq!(byte_range(None, 100).unwrap(), None);
        assert_eq!(
            byte_range(Some("bytes=10-19"), 100).unwrap(),
            Some((10, 19))
        );
        assert_eq!(byte_range(Some("bytes=50-"), 100).unwrap(), Some((50, 99)));
        assert_eq!(byte_range(Some("bytes=-20"), 100).unwrap(), Some((80, 99)));
        for value in [
            "bytes=100-",
            "bytes=20-10",
            "bytes=-0",
            "bytes=0-1,3-4",
            "items=0-1",
        ] {
            assert!(byte_range(Some(value), 100).is_err(), "{value}");
        }
    }
}
