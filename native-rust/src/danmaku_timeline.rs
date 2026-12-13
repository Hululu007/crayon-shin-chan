use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;

const MAX_ACTIVE: usize = 128;
const MAX_PENDING: usize = 256;
const MAX_LANES: usize = 32;
const MAX_TEXT_BYTES: usize = 4 * 1024;
const FONT_SIZE: f64 = 25.0;
const TOP_MARGIN: f64 = 10.0;
const SCROLL_SECONDS: f64 = 5.0;
const FIXED_SECONDS: f64 = 4.0;
const MAX_DELAY: f64 = 0.5;
const LANE_GAP: f64 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DanmakuOptions {
    pub enabled: bool,
    pub opacity: f64,
    pub font_size: f64,
}

impl Default for DanmakuOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            opacity: 1.0,
            font_size: FONT_SIZE,
        }
    }
}

impl DanmakuOptions {
    pub fn from_settings(value: &Value) -> Self {
        Self {
            // `enabled` already controls the online service; visibility is independent.
            enabled: value
                .get("visible")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            opacity: value
                .get("opacity")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
                .unwrap_or(1.0),
            font_size: value
                .get("fontSize")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && (12.0..=120.0).contains(v))
                .unwrap_or(FONT_SIZE),
        }
    }

    fn validate(self) -> Result<()> {
        ensure!(
            self.opacity.is_finite() && (0.0..=1.0).contains(&self.opacity),
            "弹幕不透明度必须在 0 到 1 之间"
        );
        ensure!(
            self.font_size.is_finite() && (12.0..=120.0).contains(&self.font_size),
            "弹幕字号必须在 12 到 120 像素之间"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FrameInput {
    pub position: f64,
    pub playing: bool,
    pub rate: f64,
    pub width: f64,
    pub height: f64,
    pub seek: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayPlan {
    pub version: u8,
    pub session: String,
    pub revision: u64,
    pub epoch: u64,
    pub paused: bool,
    pub enabled: bool,
    pub opacity: f64,
    pub sprites: Vec<Sprite>,
    pub dropped: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sprite {
    pub id: u64,
    pub text: String,
    pub color: String,
    pub mode: u8,
    pub x: f64,
    pub y: f64,
    pub to_x: f64,
    pub remaining_ms: f64,
    pub font_size: f64,
}

struct Item {
    time: f64,
    text: String,
    color: String,
    mode: u8,
    width: f64,
}

struct Pending {
    index: usize,
    first_attempt: f64,
    retry: bool,
}

struct Active {
    index: usize,
    lane: usize,
    start: f64,
    duration: f64,
    width: f64,
    speed: f64,
    mode: u8,
}

pub struct Timeline {
    session: String,
    revision: u64,
    epoch: u64,
    items: Vec<Item>,
    cursor: usize,
    active: Vec<Active>,
    pending: VecDeque<Pending>,
    previous: Option<FrameInput>,
    has_published_sprites: bool,
    dropped: usize,
    options: DanmakuOptions,
}

impl Timeline {
    pub fn new(session: impl Into<String>) -> Self {
        Self {
            session: session.into(),
            revision: 0,
            epoch: 0,
            items: Vec::new(),
            cursor: 0,
            active: Vec::new(),
            pending: VecDeque::new(),
            previous: None,
            has_published_sprites: false,
            dropped: 0,
            options: DanmakuOptions::default(),
        }
    }

    pub fn set_options(&mut self, session: &str, options: &DanmakuOptions) -> Result<()> {
        ensure!(
            !session.is_empty() && session == self.session,
            "弹幕播放会话已经失效"
        );
        options.validate()?;
        if self.options.font_size != options.font_size {
            self.previous = None;
        }
        self.options = *options;
        Ok(())
    }

    pub fn replace(&mut self, session: &str, items: &[Value]) -> Result<()> {
        if session.is_empty() || session != self.session {
            bail!("弹幕播放会话已经失效");
        }
        if items.len() > crate::danmaku::MAX_ITEMS {
            bail!("弹幕超过 50,000 条上限");
        }
        let mut parsed = Vec::with_capacity(items.len());
        let mut text_bytes = 0usize;
        for value in items {
            let Some(time) = value.get("time").and_then(Value::as_f64) else {
                bail!("弹幕时间缺失或无效");
            };
            if !time.is_finite() || time < 0.0 {
                bail!("弹幕时间必须是非负有限数");
            }
            let Some(text) = value.get("text").and_then(Value::as_str) else {
                bail!("弹幕内容缺失或无效");
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            ensure!(
                text.len() <= MAX_TEXT_BYTES,
                "单条弹幕文字超过 4 KiB 显示上限"
            );
            text_bytes = text_bytes
                .checked_add(text.len())
                .ok_or_else(|| anyhow::anyhow!("弹幕文字总量溢出"))?;
            ensure!(
                text_bytes <= crate::danmaku::MAX_XML_BYTES,
                "弹幕文字总量超过 20 MiB 显示上限"
            );
            let mode = match value.get("mode") {
                None => 0,
                Some(mode) => match mode.as_u64() {
                    Some(mode @ 0..=2) => mode as u8,
                    _ => bail!("弹幕模式无效"),
                },
            };
            let color = value
                .get("color")
                .and_then(Value::as_str)
                .filter(|color| {
                    color.len() == 7
                        && color.starts_with('#')
                        && color.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                })
                .unwrap_or("#FFFFFF")
                .to_owned();
            // A conservative glyph bound keeps collision decisions in Rust,
            // including fonts whose CJK and supplementary glyphs are wide.
            let width = text.chars().count() as f64 * FONT_SIZE * 2.0;
            parsed.push(Item {
                time,
                text: text.to_owned(),
                color,
                mode,
                width,
            });
        }
        parsed.sort_by(|left, right| left.time.total_cmp(&right.time));
        self.items = parsed;
        self.revision = self.revision.saturating_add(1);
        self.cursor = 0;
        self.active.clear();
        self.pending.clear();
        self.previous = None;
        self.dropped = 0;
        Ok(())
    }

    pub fn frame(&mut self, session: &str, frame: FrameInput) -> Option<DisplayPlan> {
        if session.is_empty()
            || session != self.session
            || !frame.position.is_finite()
            || frame.position < 0.0
            || !frame.rate.is_finite()
            || frame.rate <= 0.0
            || !frame.width.is_finite()
            || frame.width <= 0.0
            || !frame.height.is_finite()
            || frame.height <= 0.0
        {
            return None;
        }
        let rebuild = self.previous.is_none_or(|previous| {
            frame.seek
                || frame.position < previous.position
                || frame.position - previous.position > SCROLL_SECONDS
                || frame.width != previous.width
                || frame.height != previous.height
        });
        if rebuild {
            self.epoch = self.epoch.saturating_add(1);
            self.active.clear();
            self.pending.clear();
            let earliest = (frame.position - SCROLL_SECONDS).max(0.0);
            self.cursor = self.items.partition_point(|item| item.time < earliest);
        }
        self.active
            .retain(|active| frame.position < active.start + active.duration);
        self.enqueue_due(frame.position);
        self.place_pending(frame);
        self.previous = Some(frame);
        let font_size = self.options.font_size.min(frame.height).max(1.0);
        let line_height = (font_size * 1.28).ceil();
        let sprites: Vec<Sprite> = self
            .active
            .iter()
            .map(|active| {
                let item = &self.items[active.index];
                let x = if active.mode == 0 {
                    frame.width - active.speed * (frame.position - active.start)
                } else {
                    (frame.width - active.width) / 2.0
                };
                Sprite {
                    id: active.index as u64,
                    text: item.text.clone(),
                    color: item.color.clone(),
                    mode: active.mode,
                    x,
                    y: TOP_MARGIN + active.lane as f64 * line_height,
                    to_x: if active.mode == 0 { -active.width } else { x },
                    remaining_ms: (((active.start + active.duration - frame.position)
                        / frame.rate)
                        * 1000.0)
                        .min(f64::MAX),
                    font_size,
                }
            })
            .collect();
        if sprites.is_empty() {
            if !self.has_published_sprites {
                return None;
            }
            self.has_published_sprites = false;
        } else {
            self.has_published_sprites = true;
        }
        Some(DisplayPlan {
            version: 1,
            session: self.session.clone(),
            revision: self.revision,
            epoch: self.epoch,
            paused: !frame.playing,
            enabled: self.options.enabled,
            opacity: self.options.opacity,
            sprites,
            dropped: self.dropped,
        })
    }

    fn enqueue_due(&mut self, position: f64) {
        let end = self.items.partition_point(|item| item.time <= position);
        let due = end.saturating_sub(self.cursor);
        let accepted = due.min(MAX_PENDING - self.pending.len());
        self.dropped = self.dropped.saturating_add(due - accepted);
        for index in end - accepted..end {
            self.pending.push_back(Pending {
                index,
                first_attempt: position,
                retry: false,
            });
        }
        self.cursor = end;
    }

    fn place_pending(&mut self, frame: FrameInput) {
        let font_size = self.options.font_size.min(frame.height).max(1.0);
        let line_height = (font_size * 1.28).ceil();
        let lanes = (((frame.height * 0.75 - TOP_MARGIN) / line_height).floor() as usize)
            .clamp(1, MAX_LANES);
        for _ in 0..self.pending.len() {
            let Some(mut pending) = self.pending.pop_front() else {
                break;
            };
            let item = &self.items[pending.index];
            let duration = if item.mode == 0 {
                SCROLL_SECONDS
            } else {
                FIXED_SECONDS
            };
            let start = if pending.retry {
                frame.position
            } else {
                item.time
            };
            if frame.position - pending.first_attempt > MAX_DELAY
                || frame.position >= start + duration
            {
                self.dropped = self.dropped.saturating_add(1);
                continue;
            }
            let mut candidate = Active {
                index: pending.index,
                lane: 0,
                start,
                duration,
                width: item.width * font_size / FONT_SIZE,
                speed: if item.mode == 0 {
                    (frame.width + item.width * font_size / FONT_SIZE) / duration
                } else {
                    0.0
                },
                mode: item.mode,
            };
            let lane = (0..lanes).find(|offset| {
                let lane = if item.mode == 2 {
                    lanes - 1 - offset
                } else {
                    *offset
                };
                candidate.lane = lane;
                self.active
                    .iter()
                    .all(|active| Self::lane_safe(active, &candidate, frame.width))
            });
            if lane.is_some() && self.active.len() < MAX_ACTIVE {
                self.active.push(candidate);
            } else {
                pending.retry = true;
                self.pending.push_back(pending);
            }
        }
    }

    fn lane_safe(left: &Active, right: &Active, viewport_width: f64) -> bool {
        if left.lane != right.lane
            || left.start + left.duration <= right.start
            || right.start + right.duration <= left.start
        {
            return true;
        }
        if left.mode != 0 || right.mode != 0 {
            return false;
        }
        let (leader, follower) = if left.start <= right.start {
            (left, right)
        } else {
            (right, left)
        };
        let elapsed = follower.start - leader.start;
        let leader_right = viewport_width - leader.speed * elapsed + leader.width;
        let gap = viewport_width - leader_right - LANE_GAP;
        if gap < 0.0 {
            return false;
        }
        let closing_speed = follower.speed - leader.speed;
        closing_speed <= 0.0 || gap / closing_speed >= leader.duration - elapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(position: f64) -> FrameInput {
        FrameInput {
            position,
            playing: true,
            rate: 1.0,
            width: 800.0,
            height: 360.0,
            seek: false,
        }
    }

    #[test]
    fn display_settings_keep_local_visibility_independent_from_the_online_service() {
        assert_eq!(
            DanmakuOptions::from_settings(&Value::Null),
            DanmakuOptions::default()
        );
        assert_eq!(
            DanmakuOptions::from_settings(
                &json!({"enabled":false,"baseUrl":"https://example.invalid"})
            ),
            DanmakuOptions::default()
        );
        assert_eq!(
            DanmakuOptions::from_settings(
                &json!({"enabled":true,"visible":false,"opacity":0.4,"fontSize":42})
            ),
            DanmakuOptions {
                enabled: false,
                opacity: 0.4,
                font_size: 42.0
            }
        );
    }

    #[test]
    fn invalid_settings_fields_fall_back_independently() {
        assert_eq!(
            DanmakuOptions::from_settings(&json!({"visible":false,"opacity":2,"fontSize":120})),
            DanmakuOptions {
                enabled: false,
                opacity: 1.0,
                font_size: 120.0
            }
        );
        assert_eq!(
            DanmakuOptions::from_settings(&json!({"visible":"false","opacity":0,"fontSize":11})),
            DanmakuOptions {
                enabled: true,
                opacity: 0.0,
                font_size: FONT_SIZE
            }
        );
    }

    #[test]
    fn display_plan_applies_visibility_and_full_opacity_and_font_boundaries() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"弹幕"})])
            .unwrap();
        for (enabled, opacity, font_size) in [(false, 0.0, 12.0), (true, 1.0, 120.0)] {
            timeline
                .set_options(
                    "one",
                    &DanmakuOptions {
                        enabled,
                        opacity,
                        font_size,
                    },
                )
                .unwrap();
            let plan = timeline.frame("one", at(0.0)).unwrap();
            assert_eq!(plan.enabled, enabled);
            assert_eq!(plan.opacity, opacity);
            assert_eq!(plan.sprites[0].font_size, font_size);
            let serialized = serde_json::to_value(&plan).unwrap();
            assert_eq!(serialized["enabled"], enabled);
            assert_eq!(serialized["opacity"], opacity);
            assert_eq!(serialized["sprites"][0]["fontSize"], font_size);
            assert!(serialized["sprites"][0].get("font_size").is_none());
        }
    }

    #[test]
    fn stale_sessions_and_invalid_options_preserve_the_current_display_plan() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"保留"})])
            .unwrap();
        let expected = timeline.frame("one", at(0.0)).unwrap();
        let changed = DanmakuOptions {
            enabled: false,
            opacity: 0.2,
            font_size: 120.0,
        };
        assert!(timeline.set_options("old", &changed).is_err());
        assert!(timeline.set_options("", &changed).is_err());
        for invalid in [
            DanmakuOptions {
                opacity: f64::NAN,
                ..changed
            },
            DanmakuOptions {
                opacity: f64::INFINITY,
                ..changed
            },
            DanmakuOptions {
                opacity: -0.1,
                ..changed
            },
            DanmakuOptions {
                opacity: 1.1,
                ..changed
            },
            DanmakuOptions {
                font_size: f64::NAN,
                ..changed
            },
            DanmakuOptions {
                font_size: 11.0,
                ..changed
            },
            DanmakuOptions {
                font_size: 121.0,
                ..changed
            },
        ] {
            assert!(timeline.set_options("one", &invalid).is_err());
        }
        let actual = timeline.frame("one", at(0.0)).unwrap();
        assert_eq!(
            serde_json::to_value(actual).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }

    #[test]
    fn font_changes_rebuild_positions_and_lane_capacity_without_changing_the_source() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace(
                "one",
                &[
                    json!({"time":0,"text":"顶部","mode":1}),
                    json!({"time":0,"text":"底部","mode":2}),
                ],
            )
            .unwrap();
        let original = timeline.frame("one", at(0.0)).unwrap();
        timeline
            .set_options(
                "one",
                &DanmakuOptions {
                    font_size: 120.0,
                    ..DanmakuOptions::default()
                },
            )
            .unwrap();
        let larger = timeline.frame("one", at(0.0)).unwrap();
        assert!(larger.epoch > original.epoch);
        assert_eq!(larger.revision, original.revision);
        assert_eq!(larger.sprites.len(), 1);
        assert!(larger.sprites[0].x < original.sprites[0].x);
        timeline
            .set_options(
                "one",
                &DanmakuOptions {
                    font_size: 12.0,
                    ..DanmakuOptions::default()
                },
            )
            .unwrap();
        let smaller = timeline.frame("one", at(0.0)).unwrap();
        assert!(smaller.epoch > larger.epoch);
        assert_eq!(smaller.sprites.len(), 2);
        assert!(smaller.sprites[1].y > smaller.sprites[0].y);
        assert!(smaller.sprites[0].x > original.sprites[0].x);
    }

    #[test]
    fn zero_second_comments_are_visible_once_without_epsilon_rewriting() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"开场","mode":0})])
            .unwrap();
        let first = timeline.frame("one", at(0.0)).unwrap();
        let again = timeline.frame("one", at(0.0)).unwrap();
        assert_eq!(first.sprites.len(), 1);
        assert_eq!(first.sprites[0].text, "开场");
        assert_eq!(first.sprites[0].id, again.sprites[0].id);
        assert_eq!(again.sprites.len(), 1);
    }

    #[test]
    fn empty_frames_are_suppressed_until_a_published_plan_needs_clearing() {
        let mut timeline = Timeline::new("one");
        assert!(timeline.frame("one", at(0.0)).is_none());
        assert!(timeline.frame("one", at(0.25)).is_none());

        timeline
            .replace("one", &[json!({"time":0,"text":"滚动"})])
            .unwrap();
        assert_eq!(timeline.frame("one", at(0.0)).unwrap().sprites.len(), 1);

        let ended = timeline.frame("one", at(5.0)).unwrap();
        assert!(ended.sprites.is_empty());
        assert!(timeline.frame("one", at(5.25)).is_none());

        timeline
            .replace("one", &[json!({"time":0,"text":"清理"})])
            .unwrap();
        assert_eq!(timeline.frame("one", at(0.0)).unwrap().sprites.len(), 1);
        timeline.replace("one", &[]).unwrap();
        assert!(timeline.frame("one", at(0.0)).unwrap().sprites.is_empty());
        assert!(timeline.frame("one", at(0.25)).is_none());
    }

    #[test]
    fn seek_to_an_empty_range_publishes_one_clear_plan() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"滚动"})])
            .unwrap();
        assert_eq!(timeline.frame("one", at(0.0)).unwrap().sprites.len(), 1);

        let seek = timeline.frame(
            "one",
            FrameInput {
                seek: true,
                ..at(30.0)
            },
        );
        assert!(seek.unwrap().sprites.is_empty());
        assert!(timeline.frame("one", at(30.25)).is_none());
        assert!(Timeline::new("next").frame("next", at(30.0)).is_none());
    }

    #[test]
    fn scrolling_top_and_bottom_have_rust_owned_positions_and_distinct_lanes() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace(
                "one",
                &[
                    json!({"time":0,"text":"滚动","mode":0}),
                    json!({"time":0,"text":"顶部","mode":1}),
                    json!({"time":0,"text":"底部","mode":2}),
                ],
            )
            .unwrap();
        let plan = timeline.frame("one", at(0.0)).unwrap();
        assert_eq!(plan.sprites.len(), 3);
        assert_eq!(plan.sprites[0].x, 800.0);
        assert!(plan.sprites[0].to_x < 0.0);
        assert_eq!(plan.sprites[1].x, plan.sprites[1].to_x);
        assert!(plan.sprites[2].y > plan.sprites[1].y);
        assert_ne!(plan.sprites[0].y, plan.sprites[1].y);
    }

    #[test]
    fn seek_rebuilds_current_visibility_and_rewinds_zero_second_comments() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace(
                "one",
                &[
                    json!({"time":0,"text":"开场"}),
                    json!({"time":10,"text":"十秒"}),
                ],
            )
            .unwrap();
        let initial = timeline.frame("one", at(0.0)).unwrap();
        let jumped = timeline
            .frame(
                "one",
                FrameInput {
                    seek: true,
                    ..at(10.5)
                },
            )
            .unwrap();
        assert_eq!(jumped.sprites.len(), 1);
        assert_eq!(jumped.sprites[0].text, "十秒");
        assert!(jumped.sprites[0].x < 800.0);
        let rewind = timeline.frame("one", at(0.0)).unwrap();
        assert_eq!(rewind.sprites[0].text, "开场");
        assert!(initial.epoch < jumped.epoch && jumped.epoch < rewind.epoch);
    }

    #[test]
    fn replacement_and_clear_discard_old_active_and_pending_comments() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"旧内容"})])
            .unwrap();
        let old = timeline.frame("one", at(0.0)).unwrap();
        timeline
            .replace("one", &[json!({"time":0,"text":"新内容"})])
            .unwrap();
        let fresh = timeline.frame("one", at(0.0)).unwrap();
        assert!(fresh.revision > old.revision);
        assert_eq!(fresh.sprites.len(), 1);
        assert_eq!(fresh.sprites[0].text, "新内容");
        timeline.replace("one", &[]).unwrap();
        assert!(timeline.frame("one", at(0.0)).unwrap().sprites.is_empty());
        assert!(timeline.pending.is_empty());
    }

    #[test]
    fn stale_sessions_cannot_replace_clear_or_tick_the_current_timeline() {
        let mut timeline = Timeline::new("new");
        timeline
            .replace("new", &[json!({"time":0,"text":"保留"})])
            .unwrap();
        assert!(timeline.replace("old", &[]).is_err());
        assert!(timeline.frame("old", at(0.0)).is_none());
        assert_eq!(
            timeline.frame("new", at(0.0)).unwrap().sprites[0].text,
            "保留"
        );
    }

    #[test]
    fn lane_safety_blocks_a_faster_comment_that_would_catch_its_leader() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace(
                "one",
                &[
                    json!({"time":0,"text":"短"}),
                    json!({"time":0.5,"text":"长".repeat(100)}),
                ],
            )
            .unwrap();
        let narrow = FrameInput {
            height: 60.0,
            ..at(0.0)
        };
        assert_eq!(timeline.frame("one", narrow).unwrap().sprites.len(), 1);
        assert_eq!(
            timeline
                .frame(
                    "one",
                    FrameInput {
                        position: 0.5,
                        ..narrow
                    }
                )
                .unwrap()
                .sprites
                .len(),
            1
        );
        let later = timeline
            .frame(
                "one",
                FrameInput {
                    position: 1.1,
                    ..narrow
                },
            )
            .unwrap();
        assert_eq!(later.sprites.len(), 1);
        assert!(later.dropped > 0);
        assert!(timeline.pending.is_empty());
    }

    #[test]
    fn dense_inputs_keep_both_pending_and_active_queues_bounded() {
        let mut timeline = Timeline::new("one");
        let items = (0..5000)
            .map(|i| json!({"time":0,"text":format!("弹幕{i}")}))
            .collect::<Vec<_>>();
        timeline.replace("one", &items).unwrap();
        let plan = timeline.frame("one", at(0.0)).unwrap();
        assert!(timeline.pending.len() <= MAX_PENDING);
        assert!(plan.sprites.len() <= MAX_ACTIVE);
        assert!(plan.dropped > 0);
    }

    #[test]
    fn pause_rate_and_resize_are_reflected_in_the_display_plan() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"测试"})])
            .unwrap();
        let normal = timeline.frame("one", at(1.0)).unwrap();
        let paused = timeline
            .frame(
                "one",
                FrameInput {
                    playing: false,
                    ..at(1.0)
                },
            )
            .unwrap();
        assert!(paused.paused);
        assert_eq!(normal.sprites[0].x, paused.sprites[0].x);
        let fast = timeline
            .frame(
                "one",
                FrameInput {
                    rate: 2.0,
                    ..at(1.0)
                },
            )
            .unwrap();
        assert_eq!(
            normal.sprites[0].remaining_ms / 2.0,
            fast.sprites[0].remaining_ms
        );
        let resized = timeline
            .frame(
                "one",
                FrameInput {
                    width: 1200.0,
                    ..at(1.0)
                },
            )
            .unwrap();
        assert!(resized.epoch > fast.epoch);
        assert!(resized.sprites[0].x > fast.sprites[0].x);
    }

    #[test]
    fn invalid_replacement_and_frames_preserve_the_previous_valid_state() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"有效"})])
            .unwrap();
        assert!(
            timeline
                .replace("one", &[json!({"time":-1,"text":"错误"})])
                .is_err()
        );
        assert!(
            timeline
                .frame(
                    "one",
                    FrameInput {
                        position: f64::NAN,
                        ..at(0.0)
                    }
                )
                .is_none()
        );
        assert_eq!(
            timeline.frame("one", at(0.0)).unwrap().sprites[0].text,
            "有效"
        );
    }

    #[test]
    fn oversized_display_text_cannot_replace_the_previous_valid_timeline() {
        let mut timeline = Timeline::new("one");
        timeline
            .replace("one", &[json!({"time":0,"text":"保留"})])
            .unwrap();
        assert!(
            timeline
                .replace("one", &[json!({"time":0,"text":"字".repeat(1366)})])
                .is_err()
        );
        let chunk = "x".repeat(4096);
        let excessive_total = (0..5121)
            .map(|_| json!({"time":0,"text":chunk}))
            .collect::<Vec<_>>();
        assert!(timeline.replace("one", &excessive_total).is_err());
        assert_eq!(
            timeline.frame("one", at(0.0)).unwrap().sprites[0].text,
            "保留"
        );
        assert!(
            timeline
                .replace("one", &[json!({"time":0,"text":"x".repeat(4096)})])
                .is_ok()
        );
    }
}
