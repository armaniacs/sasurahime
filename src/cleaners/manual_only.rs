use crate::cleaner::{
    CleanOptions, CleanResult, Cleaner, ConfirmationRequirement, ScanResult, SelectableItem,
};
use crate::progress::ProgressReporter;
use anyhow::Result;

/// Wraps a cleaner so that `--yes` never selects it. Scan, interactive
/// selection and explicit `clean <target>` are unaffected.
pub struct ManualOnly {
    inner: Box<dyn Cleaner>,
}

impl ManualOnly {
    pub fn new(inner: Box<dyn Cleaner>) -> Self {
        Self { inner }
    }
}

impl Cleaner for ManualOnly {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn detect(&self) -> ScanResult {
        self.inner.detect()
    }

    fn clean(
        &self,
        dry_run: bool,
        reporter: &dyn ProgressReporter,
        opts: &CleanOptions,
    ) -> Result<CleanResult> {
        self.inner.clean(dry_run, reporter, opts)
    }

    fn is_available(&self) -> bool {
        self.inner.is_available()
    }

    fn risk(&self) -> crate::cleaner::Risk {
        // Display passthrough: the wrapper shows the inner target's own risk
        // (Moderate, Risky, ...) so the scan table stays informative.
        self.inner.risk()
    }

    fn sub_targets(&self) -> Vec<(&'static str, u64)> {
        self.inner.sub_targets()
    }

    fn advisory(&self) -> Option<String> {
        self.inner.advisory()
    }

    fn auto_clean_allowed(&self) -> bool {
        false
    }

    fn quits_running_apps(&self) -> bool {
        // Predicate passthrough: the wrapper is transparent for the quit
        // predicate too (PBI 87) — the registry wraps every non-Safe target
        // in this wrapper, so a quit-based inner cleaner must reach the
        // unattended selection through it, or `auto` / `clean all` would run
        // it behind the wrapper.
        self.inner.quits_running_apps()
    }

    fn supports_item_selection(&self) -> bool {
        self.inner.supports_item_selection()
    }

    fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
        self.inner.selectable_items()
    }

    fn web_confirmations(
        &self,
        selected_items: Option<&[String]>,
        sub: Option<&str>,
    ) -> Vec<ConfirmationRequirement> {
        self.inner.web_confirmations(selected_items, sub)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cleaner::ScanStatus;

    struct Stub;

    impl Cleaner for Stub {
        fn name(&self) -> &'static str {
            "stub"
        }
        fn detect(&self) -> ScanResult {
            ScanResult::new("stub", ScanStatus::Pruneable(7))
        }
        fn clean(
            &self,
            _dry_run: bool,
            _reporter: &dyn ProgressReporter,
            _opts: &CleanOptions,
        ) -> Result<CleanResult> {
            Ok(CleanResult {
                name: "stub",
                bytes_freed: 7,
                uses_trash: false,
                removal: crate::cleaner::Removal::Something,
                skipped: vec![],
            })
        }
    }

    #[test]
    fn default_cleaner_blocks_auto_clean() {
        // The trait default risk is Moderate, so an unclassified cleaner is
        // never cleaned unattended.
        assert!(!Stub.auto_clean_allowed());
        assert_eq!(crate::cleaner::Risk::Moderate, Stub.risk());
    }

    #[test]
    fn manual_only_blocks_auto_clean() {
        let c = ManualOnly::new(Box::new(Stub));
        assert!(!c.auto_clean_allowed());
    }

    #[test]
    fn manual_only_delegates_risk_for_display() {
        let c = ManualOnly::new(Box::new(Stub));
        assert_eq!(
            Stub.risk(),
            c.risk(),
            "wrapper must pass the inner risk through"
        );
    }

    #[test]
    fn manual_only_delegates_the_quit_based_predicate() {
        // PBI 87: the wrapper is transparent for the quit predicate too —
        // the registry wraps every non-Safe target in ManualOnly, so a
        // quit-based inner cleaner must reach the unattended selection
        // through it, or `auto` / `clean all` would run it behind the
        // wrapper.
        struct Quitter;

        impl Cleaner for Quitter {
            fn name(&self) -> &'static str {
                "quitter"
            }
            fn detect(&self) -> ScanResult {
                ScanResult::new("quitter", ScanStatus::NotFound)
            }
            fn clean(
                &self,
                _: bool,
                _: &dyn ProgressReporter,
                _: &CleanOptions,
            ) -> Result<CleanResult> {
                unimplemented!()
            }
            fn quits_running_apps(&self) -> bool {
                true
            }
        }

        let quitter = ManualOnly::new(Box::new(Quitter));
        assert!(
            quitter.quits_running_apps(),
            "wrapper must pass the quit predicate through"
        );
        let plain = ManualOnly::new(Box::new(Stub));
        assert!(
            !plain.quits_running_apps(),
            "a non-quitting inner cleaner keeps the default"
        );
    }

    #[test]
    fn manual_only_delegates_name_detect_and_clean() {
        let c = ManualOnly::new(Box::new(Stub));
        assert_eq!(c.name(), "stub");
        assert!(matches!(c.detect().status, ScanStatus::Pruneable(7)));
        let reporter = crate::progress::VerboseProgress::new();
        assert_eq!(
            c.clean(false, &reporter, &crate::cleaner::CleanOptions::default())
                .unwrap()
                .bytes_freed,
            7
        );
    }

    #[test]
    fn manual_only_delegates_item_selection_and_web_confirmations() {
        struct SelectableStub;
        impl Cleaner for SelectableStub {
            fn name(&self) -> &'static str {
                "selectable"
            }
            fn detect(&self) -> ScanResult {
                ScanResult::new("selectable", ScanStatus::Clean)
            }
            fn clean(
                &self,
                _: bool,
                _: &dyn ProgressReporter,
                _: &CleanOptions,
            ) -> Result<CleanResult> {
                Ok(CleanResult::empty("selectable"))
            }
            fn supports_item_selection(&self) -> bool {
                true
            }
            fn selectable_items(&self) -> Result<Vec<SelectableItem>> {
                Ok(vec![SelectableItem {
                    id: "a".into(),
                    label: "A".into(),
                    detail: None,
                    size_bytes: Some(10),
                    default_selected: false,
                    running: false,
                    warning: None,
                }])
            }
            fn web_confirmations(
                &self,
                _: Option<&[String]>,
                _: Option<&str>,
            ) -> Vec<ConfirmationRequirement> {
                vec![ConfirmationRequirement {
                    id: "c1".into(),
                    target: "selectable".into(),
                    title: "Title".into(),
                    message: "Msg".into(),
                }]
            }
        }

        let wrapped = ManualOnly::new(Box::new(SelectableStub));
        assert!(wrapped.supports_item_selection());
        assert_eq!(wrapped.selectable_items().unwrap().len(), 1);
        assert_eq!(wrapped.web_confirmations(None, None).len(), 1);
    }
}
