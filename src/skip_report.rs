//! User-facing description of a skipped entry, shared by the web and GUI
//! result views.

use crate::cleaner::{DeleteError, SkipCause};
use std::path::Path;

/// `detail` keeps the original error text whenever `reason` replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipReport {
    pub category: &'static str,
    pub reason: String,
    pub advice: Option<String>,
    pub detail: Option<String>,
}

const NO_PERMISSION: &str = "削除する権限がないため、削除できませんでした";
const NO_TRASH_PERMISSION: &str = "アクセスする権限がないため、ごみ箱へ移動できませんでした";
const TRASH_REFUSED: &str = "ごみ箱へ移動できませんでした";
const BUSY: &str = "ファイルまたはプロセスが使用中のため削除できませんでした";
const FAILED: &str = "削除に失敗しました";

// WHY no promise about Full Disk Access: whether granting it lets the removal
// succeed has not been verified.
const CONTAINER_ADVICE: &str = "macOS は ~/Library/Containers や ~/Library/Group Containers など他のアプリのデータを保護しています。Finder で場所を確認してください。「システム設定」の「プライバシーとセキュリティ」にある「フルディスクアクセス」で許可する方法もありますが、それで削除できるとは限りません";
const OWNER_ADVICE: &str = "Finder の「情報を見る」で対象の所有者とアクセス権を確認してください";

// WHY text matching is acceptable here: it only picks the wording. Whether a
// failure is skipped or fatal stays decided by the `DeleteError` variant. The
// trash backend reports a denial only as prose, and whole phrases are matched
// because the same message quotes the file name.
fn mentions_permission_denial(text: &str) -> bool {
    let lower = text.to_lowercase().replace('\u{2019}', "'");
    [
        "don't have permission",
        "permission denied",
        "operation not permitted",
        "アクセス権がない",
    ]
    .iter()
    .any(|phrase| lower.contains(phrase))
}

fn looks_internal(text: &str) -> bool {
    text.contains("(os error ") || text.contains(" { ")
}

fn permission_advice(path: &Path) -> &'static str {
    let text = path.to_string_lossy();
    if text.contains("Library/Containers") || text.contains("Library/Group Containers") {
        CONTAINER_ADVICE
    } else {
        OWNER_ADVICE
    }
}

pub fn describe_skip(cause: &SkipCause, path: &Path) -> SkipReport {
    let report = |category, reason: &str, detail| SkipReport {
        category,
        reason: reason.to_string(),
        advice: None,
        detail,
    };
    let denied = |reason, detail| SkipReport {
        advice: Some(permission_advice(path).to_string()),
        ..report("permission_denied", reason, detail)
    };
    let original = cause.to_string();
    match cause {
        SkipCause::Delete(DeleteError::PermissionDenied(_)) => {
            denied(NO_PERMISSION, Some(original))
        }
        SkipCause::Delete(DeleteError::TrashRefused(msg)) if mentions_permission_denial(msg) => {
            denied(NO_TRASH_PERMISSION, Some(original))
        }
        SkipCause::Delete(DeleteError::TrashRefused(_)) => {
            report("trash_refused", TRASH_REFUSED, Some(original))
        }
        SkipCause::Delete(DeleteError::Busy(_)) => report("busy", BUSY, Some(original)),
        SkipCause::Delete(DeleteError::Io(_)) => report("reason", FAILED, Some(original)),
        SkipCause::Reason(text) if looks_internal(text) => {
            if mentions_permission_denial(text) {
                denied(NO_PERMISSION, Some(original))
            } else {
                report("reason", FAILED, Some(original))
            }
        }
        SkipCause::Reason(_) | SkipCause::Planned(_) => report("reason", &original, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTAINER: &str = "/Users/x/Library/Group Containers/group.example";

    fn trash(msg: &str) -> SkipCause {
        SkipCause::Delete(DeleteError::TrashRefused(msg.to_string()))
    }

    #[test]
    fn trash_permission_denial_is_explained_with_container_advice() {
        let raw = "Error during a `trash` operation: Unknown { description: \"couldn\u{2019}t be moved to the trash because you don\u{2019}t have permission to access it.\" }";
        let report = describe_skip(&trash(raw), Path::new(CONTAINER));
        assert_eq!(report.category, "permission_denied");
        assert_eq!(report.reason, NO_TRASH_PERMISSION);
        assert_eq!(report.advice.as_deref(), Some(CONTAINER_ADVICE));
        assert_eq!(report.detail, Some(format!("trash failed: {raw}")));
    }

    #[test]
    fn permission_error_outside_containers_advises_checking_the_owner() {
        let cause = SkipCause::Delete(DeleteError::PermissionDenied(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        )));
        let report = describe_skip(&cause, Path::new("/Users/x/.cache/a"));
        assert_eq!(report.reason, NO_PERMISSION);
        assert_eq!(report.advice.as_deref(), Some(OWNER_ADVICE));
        assert!(report.detail.is_some());
    }

    #[test]
    fn other_failures_read_as_sentences_and_keep_the_original() {
        let path = Path::new("/Users/x/permission denied");
        let refused = describe_skip(&trash("Unknown { description: \"boom\" }"), path);
        assert_eq!(
            (refused.category, refused.reason.as_str()),
            ("trash_refused", TRASH_REFUSED)
        );
        assert_eq!(refused.advice, None);
        let busy = SkipCause::Delete(DeleteError::Busy(std::io::Error::other("busy")));
        assert_eq!(describe_skip(&busy, path).reason, BUSY);
        let io = SkipCause::Delete(DeleteError::Io(std::io::Error::other("boom")));
        assert_eq!(describe_skip(&io, path).reason, FAILED);
        assert_eq!(describe_skip(&io, path).detail.as_deref(), Some("boom"));
        let chain = SkipCause::Reason("remove: No such file (os error 2)".to_string());
        assert_eq!(describe_skip(&chain, path).reason, FAILED);
        let denied = SkipCause::Reason("remove: Permission denied (os error 13)".to_string());
        assert_eq!(describe_skip(&denied, path).reason, NO_PERMISSION);
    }

    #[test]
    fn prose_and_predicted_skips_pass_through() {
        let path = Path::new(CONTAINER);
        for cause in [
            SkipCause::Reason("Slack is running: quit it first".to_string()),
            SkipCause::Planned("permission denied (os error 13)".to_string()),
        ] {
            let report = describe_skip(&cause, path);
            assert_eq!(report.category, "reason");
            assert_eq!(report.reason, cause.to_string());
            assert_eq!((report.advice, report.detail), (None, None));
        }
    }
}
