#[derive(Clone, Copy)]
pub(crate) struct BrowseLoadGate {
    pub selected: bool,
    pub busy: bool,
    pub page: usize,
    pub pages: usize,
    pub failed: bool,
}

impl BrowseLoadGate {
    pub fn next_page(self, automatic: bool) -> Option<usize> {
        if !self.selected
            || self.busy
            || (automatic && self.failed)
            || (!self.failed && (self.page == 0 || self.page >= self.pages))
        {
            return None;
        }
        self.page.checked_add(1)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RequestStamp {
    pub generation: u64,
    pub revision: u64,
}

impl RequestStamp {
    pub fn is_current(self, generation: u64, revision: u64) -> bool {
        self.generation == generation && self.revision == revision
    }
}

pub(crate) fn near_bottom(height: f64, top: f64, viewport: f64) -> bool {
    height.is_finite()
        && top.is_finite()
        && viewport.is_finite()
        && height > 0.0
        && viewport > 0.0
        && height - top.max(0.0) - viewport < 700.0
}

pub(crate) fn accent_value(value: &str) -> &str {
    if value.len() == 7
        && value.starts_with('#')
        && value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        value
    } else {
        "#2563eb"
    }
}

pub(crate) fn density_value(value: &str) -> &str {
    match value {
        "compact" | "comfortable" => value,
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> BrowseLoadGate {
        BrowseLoadGate {
            selected: true,
            busy: false,
            page: 3,
            pages: 7,
            failed: false,
        }
    }

    #[test]
    fn restored_category_continues_after_its_saved_page() {
        assert_eq!(ready().next_page(true), Some(4));
    }

    #[test]
    fn automatic_loading_waits_for_selection_and_a_completed_first_page() {
        assert_eq!(
            BrowseLoadGate {
                selected: false,
                ..ready()
            }
            .next_page(true),
            None
        );
        assert_eq!(BrowseLoadGate { page: 0, ..ready() }.next_page(true), None);
    }

    #[test]
    fn busy_and_final_pages_cannot_start_another_load() {
        assert_eq!(
            BrowseLoadGate {
                busy: true,
                ..ready()
            }
            .next_page(false),
            None
        );
        assert_eq!(BrowseLoadGate { page: 7, ..ready() }.next_page(true), None);
    }

    #[test]
    fn failed_page_requires_an_explicit_retry() {
        let state = BrowseLoadGate {
            failed: true,
            ..ready()
        };
        assert_eq!(state.next_page(true), None);
        assert_eq!(state.next_page(false), Some(4));
        let first_page = BrowseLoadGate {
            page: 0,
            pages: 0,
            ..state
        };
        assert_eq!(first_page.next_page(true), None);
        assert_eq!(first_page.next_page(false), Some(1));
    }

    #[test]
    fn late_scroll_and_results_are_rejected_after_cancellation_or_source_changes() {
        let request = RequestStamp {
            generation: 12,
            revision: 4,
        };
        assert!(request.is_current(12, 4));
        assert!(!request.is_current(13, 4));
        assert!(!request.is_current(12, 5));
    }

    #[test]
    fn only_valid_near_bottom_measurements_trigger_loading() {
        assert!(near_bottom(3000.0, 1501.0, 800.0));
        assert!(!near_bottom(3000.0, 1500.0, 800.0));
        assert!(near_bottom(600.0, 0.0, 800.0));
        assert!(!near_bottom(3000.0, f64::NAN, 800.0));
        assert!(!near_bottom(3000.0, 3000.0, 0.0));
    }

    #[test]
    fn appearance_preserves_supported_settings_and_rejects_css_payloads() {
        assert_eq!(accent_value("#12aBcD"), "#12aBcD");
        assert_eq!(accent_value("red;display:none"), "#2563eb");
        assert_eq!(density_value("compact"), "compact");
        assert_eq!(density_value("comfortable"), "comfortable");
        assert_eq!(density_value("unknown"), "");
    }
}
