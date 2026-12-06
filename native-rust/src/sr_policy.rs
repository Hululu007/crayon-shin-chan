use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Off,
    Low,
    Balanced,
    High,
}
impl Mode {
    pub fn parse(value: &str) -> Self {
        match value {
            "off" => Self::Off,
            "low" => Self::Low,
            "balanced" => Self::Balanced,
            "high" => Self::High,
            _ => Self::Auto,
        }
    }
    fn ceiling(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Low => 1,
            Self::Balanced => 2,
            Self::Auto | Self::High => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Off,
    Low,
    Balanced,
    High,
}
impl Tier {
    fn from_rank(rank: u8) -> Self {
        match rank {
            1 => Self::Low,
            2 => Self::Balanced,
            3 => Self::High,
            _ => Self::Off,
        }
    }
    fn rank(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Low => 1,
            Self::Balanced => 2,
            Self::High => 3,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Sample {
    pub now: f64,
    pub source_width: Option<f64>,
    pub source_height: Option<f64>,
    pub output_width: Option<f64>,
    pub output_height: Option<f64>,
    pub fps: Option<f64>,
    pub total_frames: Option<f64>,
    pub dropped_frames: Option<f64>,
    pub gpu_ms: Option<f64>,
    pub processing_ms: Option<f64>,
    pub reliable_timing: bool,
    pub timing_tier: Option<Tier>,
    pub frame_interval_ms: Option<f64>,
    pub paused: bool,
    pub hidden: bool,
    pub supported: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub mode: Mode,
    pub tier: Tier,
    pub reason: &'static str,
    pub budget_ms: f64,
    pub measured_ms: Option<f64>,
    pub dropped_ratio: Option<f64>,
    pub max_tier: Tier,
    pub bypass: bool,
    pub probe: bool,
}

#[derive(Clone)]
pub struct Policy {
    mode: Mode,
    rank: u8,
    last_now: Option<f64>,
    context: Option<[f64; 5]>,
    baseline: Option<(f64, f64)>,
    warm_until: f64,
    cool_until: f64,
    good_since: Option<f64>,
    bad_since: Option<f64>,
    off_until: f64,
    suspended: bool,
    probe: bool,
    measured_ms: Option<f64>,
    dropped_ratio: Option<f64>,
    cadence_sum: f64,
    cadence_samples: u32,
    cadence_elapsed: f64,
    cadence: f64,
    calibrated: bool,
    decision: Decision,
}
impl Policy {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            rank: 1,
            last_now: None,
            context: None,
            baseline: None,
            warm_until: 0.0,
            cool_until: 0.0,
            good_since: None,
            bad_since: None,
            off_until: 0.0,
            suspended: false,
            probe: false,
            measured_ms: None,
            dropped_ratio: None,
            cadence_sum: 0.0,
            cadence_samples: 0,
            cadence_elapsed: 0.0,
            cadence: 1.0,
            calibrated: false,
            decision: Decision {
                mode,
                tier: Tier::Off,
                reason: "awaiting-context",
                budget_ms: 0.0,
                measured_ms: None,
                dropped_ratio: None,
                max_tier: Tier::Low,
                bypass: true,
                probe: false,
            },
        }
    }
    pub fn snapshot(&self) -> Decision {
        self.decision.clone()
    }
    pub fn reset(&mut self) -> Decision {
        *self = Self::new(self.mode);
        self.snapshot()
    }
    pub fn set_mode(&mut self, mode: Mode) -> Decision {
        if self.mode == mode {
            return self.snapshot();
        }
        let previous = self.snapshot();
        *self = Self::new(mode);
        let limit = mode.ceiling().min(1);
        self.decision = Decision {
            mode,
            tier: Tier::from_rank(previous.tier.rank().min(limit)),
            max_tier: Tier::from_rank(previous.max_tier.rank().min(limit)),
            reason: "mode-change",
            probe: false,
            ..previous
        };
        self.decision.bypass = self.decision.tier == Tier::Off;
        self.snapshot()
    }
    fn clear_windows(&mut self) {
        self.dropped_ratio = None;
        self.cadence_sum = 0.0;
        self.cadence_samples = 0;
        self.cadence_elapsed = 0.0;
        self.cadence = 1.0;
    }
    fn result(&mut self, reason: &'static str, bypass: bool, budget: f64, ceiling: u8) -> Decision {
        let bypass = bypass || self.rank == 0;
        self.decision = Decision {
            mode: self.mode,
            tier: if bypass {
                Tier::Off
            } else {
                Tier::from_rank(self.rank)
            },
            reason,
            budget_ms: budget,
            measured_ms: self.measured_ms,
            dropped_ratio: self.dropped_ratio,
            max_tier: Tier::from_rank(ceiling.min(if self.calibrated { 3 } else { 1 })),
            bypass,
            probe: !bypass && self.probe,
        };
        self.snapshot()
    }
    pub fn update(&mut self, sample: &Sample) -> Decision {
        let now = sample.now;
        if !valid(now, 0.0, f64::MAX) || self.last_now.is_some_and(|last| now <= last) {
            return self.snapshot();
        }
        let elapsed = self.last_now.map_or(0.0, |last| now - last);
        let gap = elapsed > 3000.0;
        self.last_now = Some(now);
        let fps = bounded(sample.fps, 1.0, 240.0).unwrap_or(60.0);
        let budget = 6.0_f64.min(300.0 / fps);
        let dims = [
            sample.source_width,
            sample.source_height,
            sample.output_width,
            sample.output_height,
        ];
        let valid_size = dims
            .iter()
            .all(|value| bounded(*value, 1.0, 16384.0).is_some());
        let dims = dims.map(|value| value.unwrap_or(0.0));
        let scale = if valid_size {
            (dims[2] / dims[0]).max(dims[3] / dims[1])
        } else {
            0.0
        };
        let work = if valid_size {
            dims[2] * dims[3] * fps
        } else {
            0.0
        };
        let ceiling = self
            .mode
            .ceiling()
            .min(if work > 500_000_000.0 { 0 } else { 3 });
        let counter = match (
            bounded(sample.total_frames, 0.0, f64::MAX),
            bounded(sample.dropped_frames, 0.0, f64::MAX),
        ) {
            (Some(total), Some(dropped)) if dropped <= total => Some((total, dropped)),
            _ => None,
        };
        if sample.hidden || sample.paused {
            self.suspended = true;
            self.baseline = None;
            self.measured_ms = None;
            self.good_since = None;
            self.bad_since = None;
            self.calibrated = false;
            self.clear_windows();
            return self.result(
                if sample.hidden { "hidden" } else { "paused" },
                true,
                budget,
                ceiling,
            );
        }
        if self.mode == Mode::Off
            || sample.supported == Some(false)
            || !valid_size
            || scale <= 1.03
            || ceiling == 0
        {
            self.context = None;
            self.baseline = None;
            self.measured_ms = None;
            self.good_since = None;
            self.bad_since = None;
            self.calibrated = false;
            self.clear_windows();
            let reason = if self.mode == Mode::Off {
                "disabled"
            } else if sample.supported == Some(false) {
                "unsupported"
            } else if !valid_size {
                "missing-size"
            } else if scale <= 1.03 {
                "native-resolution"
            } else {
                "workload-limit"
            };
            return self.result(reason, true, budget, ceiling);
        }
        let context = [
            dims[0],
            dims[1],
            dims[2],
            dims[3],
            (fps / 5.0).round() * 5.0,
        ];
        if self.context != Some(context) || gap || self.suspended {
            self.context = Some(context);
            self.rank = 1;
            self.baseline = counter;
            self.measured_ms = None;
            self.warm_until = now + 2000.0;
            self.cool_until = self.warm_until;
            self.good_since = None;
            self.bad_since = None;
            self.off_until = 0.0;
            self.suspended = false;
            self.probe = false;
            self.calibrated = false;
            self.clear_windows();
            return self.result("cold-start", false, budget, ceiling);
        }
        self.rank = self
            .rank
            .min(ceiling.min(if self.calibrated { 3 } else { 1 }));
        match (counter, self.baseline) {
            (Some((total, dropped)), Some((old_total, old_dropped)))
                if total >= old_total && dropped >= old_dropped =>
            {
                if total - old_total >= fps.max(30.0) {
                    let ratio = (dropped - old_dropped) / (total - old_total);
                    self.dropped_ratio = (ratio <= 1.0).then_some(ratio);
                    self.baseline = counter;
                }
            }
            _ => {
                self.baseline = counter;
                self.dropped_ratio = None;
            }
        }
        // Only completed, tier-matched measurements establish GPU headroom.
        let timing = bounded(sample.gpu_ms, 0.001, 1000.0).or_else(|| {
            if sample.reliable_timing {
                bounded(sample.processing_ms, 0.001, 1000.0)
            } else {
                None
            }
        });
        self.measured_ms = if sample.timing_tier == Some(Tier::from_rank(self.rank)) {
            timing
        } else {
            None
        };
        if self.rank != 0 && self.measured_ms.is_some() {
            self.calibrated = true;
        }
        if let Some(interval) = bounded(sample.frame_interval_ms, 1.0, 1000.0) {
            self.cadence_sum += interval * fps / 1000.0;
            self.cadence_samples += 1;
            self.cadence_elapsed += elapsed;
            if self.cadence_elapsed >= 500.0 {
                self.cadence = self.cadence_sum / f64::from(self.cadence_samples);
                self.cadence_sum = 0.0;
                self.cadence_samples = 0;
                self.cadence_elapsed = 0.0;
            }
        } else {
            self.cadence = 1.0;
            self.cadence_sum = 0.0;
            self.cadence_samples = 0;
            self.cadence_elapsed = 0.0;
        }
        let load = if self.rank == 0 {
            0.0
        } else {
            self.measured_ms.unwrap_or(0.0) / budget
        };
        let severe =
            load >= 1.8 || self.dropped_ratio.is_some_and(|v| v >= 0.1) || self.cadence >= 1.8;
        let bad =
            load >= 1.1 || self.dropped_ratio.is_some_and(|v| v >= 0.035) || self.cadence >= 1.25;
        let good = self.measured_ms.is_some()
            && load < 0.55
            && self.dropped_ratio.is_none_or(|v| v < 0.01)
            && self.cadence < 1.1;
        if self.rank == 0 {
            self.good_since = None;
            self.bad_since = None;
            self.measured_ms = None;
            if now < self.off_until || bad {
                return self.result("performance-limit", false, budget, ceiling);
            }
            self.rank = 1;
            self.probe = true;
            self.warm_until = now + 2000.0;
            self.cool_until = now + 8000.0;
            return self.result("probe", false, budget, ceiling);
        }
        if severe || bad {
            self.good_since = None;
            let bad_since = *self.bad_since.get_or_insert(now);
            if severe || now - bad_since >= 500.0 {
                self.rank = if severe {
                    0
                } else {
                    self.rank.saturating_sub(1)
                };
                self.off_until = now + 15000.0;
                self.cool_until = now + 10000.0;
                self.bad_since = None;
                self.probe = false;
                return self.result("over-budget", false, budget, ceiling);
            }
            return self.result("pressure", false, budget, ceiling);
        }
        self.bad_since = None;
        if !good || now < self.warm_until {
            self.good_since = None;
        } else {
            self.good_since.get_or_insert(now);
        }
        let max_rank = ceiling.min(if self.calibrated { 3 } else { 1 });
        if self.good_since.is_some_and(|since| now - since >= 6000.0)
            && now >= self.cool_until
            && self.rank < max_rank
        {
            self.rank += 1;
            self.good_since = None;
            self.probe = false;
            self.cool_until = now + 6000.0;
            return self.result("headroom", false, budget, ceiling);
        }
        if self.probe && self.measured_ms.is_some() {
            self.probe = false;
        }
        let reason = if now < self.warm_until {
            "warming"
        } else if self.measured_ms.is_none() {
            "awaiting-timing"
        } else {
            "stable"
        };
        self.result(reason, false, budget, ceiling)
    }
}

fn valid(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && value >= min && value <= max
}
fn bounded(value: Option<f64>, min: f64, max: f64) -> Option<f64> {
    value.filter(|v| valid(*v, min, max))
}
