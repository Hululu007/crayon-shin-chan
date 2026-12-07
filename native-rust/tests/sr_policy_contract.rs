use crayon_core::sr_policy::{Mode, Policy, Sample, Tier};

struct Harness {
    policy: Policy,
    now: f64,
    frames: f64,
    dropped: f64,
}
impl Harness {
    fn new(mode: Mode) -> Self {
        Self {
            policy: Policy::new(mode),
            now: -500.0,
            frames: 0.0,
            dropped: 0.0,
        }
    }
    fn sample(&mut self, change: impl FnOnce(&mut Sample)) -> crayon_core::sr_policy::Decision {
        self.now += 500.0;
        self.frames += 30.0;
        let mut input = Sample {
            now: self.now,
            source_width: Some(1280.0),
            source_height: Some(720.0),
            output_width: Some(1920.0),
            output_height: Some(1080.0),
            fps: Some(60.0),
            total_frames: Some(self.frames),
            dropped_frames: Some(self.dropped),
            gpu_ms: Some(0.5),
            timing_tier: Some(self.policy.snapshot().tier),
            ..Default::default()
        };
        change(&mut input);
        self.now = input.now;
        self.policy.update(&input)
    }
    fn run(
        &mut self,
        count: usize,
        change: impl Fn(&mut Sample),
    ) -> crayon_core::sr_policy::Decision {
        let mut state = self.policy.snapshot();
        for _ in 0..count {
            state = self.sample(&change);
        }
        state
    }
}

#[test]
fn cold_start_requires_sustained_completed_headroom() {
    let mut h = Harness::new(Mode::Auto);
    assert_eq!(h.sample(|_| {}).tier, Tier::Low);
    assert_eq!(h.run(12, |_| {}).tier, Tier::Low);
    assert_eq!(h.run(8, |_| {}).tier, Tier::Balanced);
    assert_eq!(h.run(16, |_| {}).tier, Tier::High);
}

#[test]
fn pressure_downgrades_and_severe_pressure_disables() {
    let mut h = Harness::new(Mode::Auto);
    assert_eq!(h.run(40, |_| {}).tier, Tier::High);
    assert_eq!(h.sample(|s| s.gpu_ms = Some(6.0)).tier, Tier::High);
    assert_eq!(h.sample(|s| s.gpu_ms = Some(6.0)).tier, Tier::Balanced);
    assert_eq!(h.run(2, |s| s.gpu_ms = Some(6.0)).tier, Tier::Low);
    assert_eq!(h.sample(|s| s.gpu_ms = Some(20.0)).tier, Tier::Off);
}

#[test]
fn disabled_policy_probes_after_cooldown_without_stale_timing() {
    let mut h = Harness::new(Mode::Auto);
    h.run(40, |_| {});
    h.sample(|s| s.gpu_ms = Some(20.0));
    assert_eq!(h.run(20, |s| s.gpu_ms = None).tier, Tier::Off);
    let probe = h.run(11, |s| s.gpu_ms = None);
    assert_eq!(probe.tier, Tier::Low);
    assert!(probe.probe);
    assert_eq!(h.run(12, |_| {}).tier, Tier::Low);
    assert_eq!(h.run(12, |_| {}).tier, Tier::Balanced);
}

#[test]
fn alternating_pressure_does_not_oscillate() {
    let mut h = Harness::new(Mode::Auto);
    h.run(40, |_| {});
    h.run(2, |s| s.gpu_ms = Some(6.0));
    let mut previous = h.policy.snapshot().tier;
    let mut changes = 0;
    for i in 0..80 {
        let tier = h
            .sample(|s| s.gpu_ms = Some(if i % 2 == 0 { 5.6 } else { 4.9 }))
            .tier;
        if previous != tier {
            changes += 1;
        }
        previous = tier;
    }
    assert!(changes <= 2);
    assert_ne!(previous, Tier::High);
}

#[test]
fn invalid_geometry_native_resolution_and_unsupported_renderers_bypass() {
    let mut h = Harness::new(Mode::High);
    for case in 0..6 {
        let state = h.sample(|s| match case {
            0 => {
                s.output_width = Some(1280.0);
                s.output_height = Some(720.0);
            }
            1 => {
                s.output_width = Some(640.0);
                s.output_height = Some(360.0);
            }
            2 => {
                s.source_width = Some(3840.0);
                s.source_height = Some(2160.0);
            }
            3 => s.output_width = Some(0.0),
            4 => s.output_height = None,
            _ => s.supported = Some(false),
        });
        assert_eq!(state.tier, Tier::Off);
        assert!(state.bypass);
    }
}

#[test]
fn fps_budget_and_absolute_workload_limit_are_enforced() {
    let normal = Harness::new(Mode::Auto).sample(|s| s.fps = Some(30.0));
    let fast = Harness::new(Mode::Auto).sample(|s| s.fps = Some(120.0));
    assert!(fast.budget_ms < normal.budget_ms / 2.0);
    let mut h = Harness::new(Mode::High);
    let large = h.sample(|s| {
        s.output_width = Some(7680.0);
        s.output_height = Some(4320.0);
        s.fps = Some(120.0);
    });
    assert_eq!(large.tier, Tier::Off);
    assert_eq!(large.max_tier, Tier::Off);
    assert_eq!(large.reason, "workload-limit");
    assert_eq!(
        h.run(40, |s| {
            s.output_width = Some(2500.0);
            s.output_height = Some(2000.0);
            s.fps = Some(100.0);
        })
        .tier,
        Tier::High
    );
}

#[test]
fn only_reliable_current_tier_timing_unlocks_calibration() {
    for case in 0..4 {
        let state = Harness::new(Mode::Auto).run(60, |s| {
            s.output_width = Some(3840.0);
            s.output_height = Some(2160.0);
            match case {
                0 => s.gpu_ms = None,
                1 => {
                    s.gpu_ms = None;
                    s.processing_ms = Some(0.01);
                }
                2 => s.timing_tier = None,
                _ => s.timing_tier = Some(Tier::High),
            }
        });
        assert_eq!(state.tier, Tier::Low);
        assert_eq!(state.max_tier, Tier::Low);
    }
    let state = Harness::new(Mode::Auto).run(40, |s| {
        s.gpu_ms = None;
        s.processing_ms = Some(0.5);
        s.reliable_timing = true;
    });
    assert_eq!(state.tier, Tier::High);
}

#[test]
fn asynchronous_missing_measurements_keep_calibration_but_not_values() {
    let mut h = Harness::new(Mode::Auto);
    assert_eq!(h.run(40, |_| {}).tier, Tier::High);
    let state = h.run(8, |s| s.gpu_ms = None);
    assert_eq!(state.tier, Tier::High);
    assert_eq!(state.max_tier, Tier::High);
    assert_eq!(state.measured_ms, None);
    let state = h.run(8, |s| {
        s.gpu_ms = Some(20.0);
        s.timing_tier = Some(Tier::Low);
    });
    assert_eq!(state.tier, Tier::High);
    assert_eq!(state.measured_ms, None);
}

#[test]
fn context_changes_and_suspension_discard_calibration() {
    for case in 0..8 {
        let mut h = Harness::new(Mode::Auto);
        assert_eq!(h.run(40, |_| {}).tier, Tier::High);
        let state = if case == 7 {
            h.policy.reset()
        } else {
            h.sample(|s| match case {
                0 => s.source_width = Some(960.0),
                1 => s.output_width = Some(2560.0),
                2 => s.fps = Some(30.0),
                3 => s.paused = true,
                4 => s.hidden = true,
                5 => s.now = 100000.0,
                _ => s.supported = Some(false),
            })
        };
        assert_eq!(state.max_tier, Tier::Low);
        assert_eq!(h.run(40, |s| s.gpu_ms = None).tier, Tier::Low);
        assert_eq!(h.run(40, |_| {}).tier, Tier::High);
    }
}

#[test]
fn manual_modes_are_ceilings_and_mode_change_revokes_calibration() {
    for (mode, tier) in [
        (Mode::Off, Tier::Off),
        (Mode::Low, Tier::Low),
        (Mode::Balanced, Tier::Balanced),
        (Mode::High, Tier::High),
    ] {
        let mut h = Harness::new(mode);
        assert_eq!(h.run(40, |_| {}).tier, tier);
        if mode != Mode::Off {
            assert_eq!(h.sample(|s| s.gpu_ms = Some(20.0)).tier, Tier::Off);
        }
    }
    let mut h = Harness::new(Mode::Balanced);
    h.run(40, |_| {});
    let changed = h.policy.set_mode(Mode::High);
    assert_eq!(changed.tier, Tier::Low);
    assert_eq!(changed.max_tier, Tier::Low);
    assert_eq!(h.run(40, |s| s.gpu_ms = None).tier, Tier::Low);
    assert_eq!(h.run(40, |_| {}).tier, Tier::High);
    assert_eq!(Mode::parse("invalid"), Mode::Auto);
}

#[test]
fn decode_drops_and_callback_cadence_can_disable_without_gpu_timing() {
    let mut h = Harness::new(Mode::Auto);
    h.sample(|s| s.gpu_ms = None);
    for _ in 0..3 {
        h.dropped += 2.0;
        h.sample(|s| s.gpu_ms = None);
    }
    assert_eq!(h.policy.snapshot().tier, Tier::Off);
    let mut h = Harness::new(Mode::Auto);
    h.sample(|s| s.gpu_ms = None);
    assert_eq!(
        h.run(2, |s| {
            s.gpu_ms = None;
            s.frame_interval_ms = Some(24.0);
        })
        .tier,
        Tier::Off
    );
}

#[test]
fn invalid_timestamps_counters_and_nonfinite_timing_cannot_upgrade() {
    let mut h = Harness::new(Mode::Auto);
    let before = h.sample(|_| {});
    for now in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
        assert_eq!(
            h.policy.update(&Sample {
                now,
                ..Default::default()
            }),
            before
        );
    }
    assert_eq!(
        h.run(40, |s| {
            s.gpu_ms = Some(f64::NAN);
            s.total_frames = Some(-20.0);
            s.dropped_frames = Some(f64::INFINITY);
        })
        .tier,
        Tier::Low
    );
    assert_eq!(
        h.run(40, |s| {
            s.gpu_ms = Some(-1.0);
            s.processing_ms = Some(f64::INFINITY);
            s.reliable_timing = true;
        })
        .tier,
        Tier::Low
    );
}

#[test]
fn single_dropped_frame_and_slow_callback_are_noise() {
    let mut policy = Policy::new(Mode::Auto);
    let mut now = 0.0;
    for frame in 0..=180 {
        let interval = if frame == 30 { 80.0 } else { 1000.0 / 60.0 };
        now += interval;
        let state = policy.update(&Sample {
            now,
            source_width: Some(1280.0),
            source_height: Some(720.0),
            output_width: Some(1920.0),
            output_height: Some(1080.0),
            fps: Some(60.0),
            total_frames: Some(f64::from(frame)),
            dropped_frames: Some(if frame >= 30 { 1.0 } else { 0.0 }),
            frame_interval_ms: Some(interval),
            ..Default::default()
        });
        assert_eq!(state.tier, Tier::Low);
    }
}

#[test]
fn ten_percent_drops_disable_at_video_frame_cadence() {
    let mut policy = Policy::new(Mode::Auto);
    for frame in 0..=65 {
        policy.update(&Sample {
            now: f64::from(frame) * 1000.0 / 60.0,
            source_width: Some(1280.0),
            source_height: Some(720.0),
            output_width: Some(1920.0),
            output_height: Some(1080.0),
            fps: Some(60.0),
            total_frames: Some(f64::from(frame)),
            dropped_frames: Some(f64::from(frame / 10)),
            frame_interval_ms: Some(1000.0 / 60.0),
            ..Default::default()
        });
    }
    let state = policy.snapshot();
    assert_eq!(state.tier, Tier::Off);
    assert!(state.dropped_ratio.unwrap() >= 0.1);
}

#[test]
fn reset_keeps_mode_and_snapshot_is_owned() {
    let mut h = Harness::new(Mode::Balanced);
    h.run(40, |_| {});
    let mut copy = h.policy.snapshot();
    copy.tier = Tier::High;
    assert_eq!(copy.tier, Tier::High);
    assert_eq!(h.policy.snapshot().tier, Tier::Balanced);
    let state = h.policy.reset();
    assert_eq!(state.mode, Mode::Balanced);
    assert_eq!(state.tier, Tier::Off);
    assert_eq!(h.sample(|_| {}).tier, Tier::Low);
}
