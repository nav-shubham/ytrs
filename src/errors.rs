/// Classification of yt-dlp errors and warnings for self-repair and run control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorClass {
    /// Extractor/signature/format/403 error: check Deno, update yt-dlp, retry once.
    Repair(String),
    /// Per-video permanent condition: fail item without updating yt-dlp.
    Skip(String),
    /// Global/environment problem: stop the run, keep items queued, count no attempt.
    Stop(StopReason),
    /// Unclassified error: use standard retry loop up to MAX_ATTEMPTS.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    NoNetwork,
    RateLimited,
    DiskFull,
}

impl StopReason {
    pub fn label(self) -> &'static str {
        match self {
            StopReason::NoNetwork => "no network",
            StopReason::RateLimited => "HTTP 429 (rate limited)",
            StopReason::DiskFull => "disk full",
        }
    }
}

/// Checks preflight stderr warnings for signature or n challenge solving failures.
/// Triggers repair before downloading so a low-quality file is never saved as `done`.
pub fn has_preflight_repair_warning(stderr: &str) -> Option<String> {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("signature solving failed") {
        return Some("Signature solving failed".to_string());
    }
    if lower.contains("n challenge solving failed") {
        return Some("n challenge solving failed".to_string());
    }
    None
}

/// Returns true if stderr looks like a disk-full / out-of-space error.
pub fn is_disk_full_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("no space left on device")
        || lower.contains("enospc")
        || lower.contains("disk full")
        || lower.contains("not enough space on the disk")
        || lower.contains("there is not enough space")
}

/// Returns true if stderr looks like a network connectivity / DNS / timeout error.
pub fn is_network_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("failed to resolve")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("network is unreachable")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("name or service not known")
        || lower.contains("getaddrinfo failed")
        || lower.contains("no route to host")
        || lower.contains("network is down")
        || lower.contains("connection timed out")
        || lower.contains("read timed out")
        || lower.contains("could not resolve host")
        || lower.contains("unable to connect to proxy")
        || lower.contains("remote end closed connection")
        || lower.contains("errno 101")
        || lower.contains("errno 110")
        || lower.contains("errno -3")
        || lower.contains("errno -2")
}

/// Returns true if stderr indicates a SponsorBlock outage rather than a YouTube failure.
pub fn is_sponsorblock_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("sponsorblock") || lower.contains("sponsor.ajay.app")
}

/// Returns true if stderr suggests trying local cookies with `ytrs retry <id> --cookies`.
pub fn needs_cookies_hint(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("sign in to confirm")
        || lower.contains("age-restricted")
        || lower.contains("members-only")
        || lower.contains("members only")
        || lower.contains("join this channel")
        || lower.contains("login required")
        || lower.contains("use --cookies")
}

fn is_rate_limited(lower: &str) -> bool {
    lower.contains("http error 429")
        || lower.contains("http 429")
        || lower.contains("429: too many requests")
        || lower.contains("too many requests")
}

fn match_skip_reason(lower: &str) -> Option<&'static str> {
    if lower.contains("private video")
        || lower.contains("this video is private")
        || lower.contains("sign in if you've been granted access")
    {
        return Some("private video");
    }
    if lower.contains("members-only")
        || lower.contains("members only")
        || lower.contains("join this channel")
    {
        return Some("members-only video");
    }
    if lower.contains("age-restricted")
        || lower.contains("confirm your age")
        || lower.contains("sign in to confirm your age")
    {
        return Some("age-restricted video");
    }
    if lower.contains("not available in your country")
        || lower.contains("not made this video available in your country")
        || lower.contains("blocked it in your country")
        || lower.contains("region-blocked")
        || lower.contains("geo-restricted")
        || lower.contains("geoblocked")
    {
        return Some("region-blocked video");
    }
    if lower.contains("video unavailable")
        || lower.contains("has been removed")
        || lower.contains("no longer available")
        || lower.contains("video has been deleted")
        || lower.contains("account associated with this video has been terminated")
    {
        return Some("deleted or unavailable video");
    }
    None
}

fn match_repair_reason(lower: &str) -> Option<&'static str> {
    if lower.contains("signature solving failed") {
        return Some("Signature solving failed");
    }
    if lower.contains("n challenge solving failed") {
        return Some("n challenge solving failed");
    }
    if lower.contains("unable to extract") {
        return Some("Unable to extract");
    }
    if lower.contains("requested format is not available") {
        return Some("Requested format is not available");
    }
    if lower.contains("http error 403")
        || lower.contains("http 403")
        || lower.contains("403: forbidden")
    {
        return Some("HTTP 403");
    }
    None
}

/// Classifies yt-dlp stderr/warning text into Repair, Skip, Stop, or Other.
pub fn classify_error(text: &str) -> ErrorClass {
    let lower = text.to_ascii_lowercase();

    // Stop conditions take precedence so we never waste updates or attempts.
    if is_disk_full_error(&lower) {
        return ErrorClass::Stop(StopReason::DiskFull);
    }
    if is_rate_limited(&lower) {
        return ErrorClass::Stop(StopReason::RateLimited);
    }
    if is_network_error(&lower) {
        return ErrorClass::Stop(StopReason::NoNetwork);
    }

    if let Some(reason) = match_skip_reason(&lower) {
        return ErrorClass::Skip(reason.to_string());
    }
    if let Some(reason) = match_repair_reason(&lower) {
        return ErrorClass::Repair(reason.to_string());
    }

    ErrorClass::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_repair_errors_and_warnings() {
        assert_eq!(
            classify_error(
                "WARNING: [youtube] abc: Signature solving failed: Some formats may be missing"
            ),
            ErrorClass::Repair("Signature solving failed".to_string())
        );
        assert_eq!(
            classify_error(
                "WARNING: [youtube] abc: n challenge solving failed: Some formats may be missing"
            ),
            ErrorClass::Repair("n challenge solving failed".to_string())
        );
        assert_eq!(
            classify_error(
                "ERROR: [youtube] abc: Unable to extract uploader id; please report this issue"
            ),
            ErrorClass::Repair("Unable to extract".to_string())
        );
        assert_eq!(
            classify_error(
                "ERROR: [youtube] abc: Requested format is not available. Use --list-formats"
            ),
            ErrorClass::Repair("Requested format is not available".to_string())
        );
        assert_eq!(
            classify_error("ERROR: unable to download video data: HTTP Error 403: Forbidden"),
            ErrorClass::Repair("HTTP 403".to_string())
        );
    }

    #[test]
    fn classifies_skip_errors_without_repair() {
        assert!(matches!(
            classify_error(
                "ERROR: [youtube] abc: Private video. Sign in if you've been granted access"
            ),
            ErrorClass::Skip(_)
        ));
        assert!(matches!(
            classify_error("ERROR: [youtube] abc: Video unavailable. This video has been removed by the uploader"),
            ErrorClass::Skip(_)
        ));
        assert!(matches!(
            classify_error(
                "ERROR: [youtube] abc: Join this channel to get access to members-only content"
            ),
            ErrorClass::Skip(_)
        ));
        assert!(matches!(
            classify_error("ERROR: [youtube] abc: Sign in to confirm your age. This video may be inappropriate for some users."),
            ErrorClass::Skip(_)
        ));
        assert!(matches!(
            classify_error("ERROR: [youtube] abc: Video unavailable. The uploader has not made this video available in your country"),
            ErrorClass::Skip(_)
        ));
    }

    #[test]
    fn classifies_stop_errors() {
        assert_eq!(
            classify_error(
                "ERROR: Unable to download webpage: <urlopen error [Errno -3] Temporary failure in name resolution>"
            ),
            ErrorClass::Stop(StopReason::NoNetwork)
        );
        assert_eq!(
            classify_error("ERROR: [youtube] abc: Unable to download API page: HTTP Error 429: Too Many Requests"),
            ErrorClass::Stop(StopReason::RateLimited)
        );
        assert_eq!(
            classify_error("ERROR: unable to write data: [Errno 28] No space left on device"),
            ErrorClass::Stop(StopReason::DiskFull)
        );
        assert_eq!(
            classify_error("OSError: There is not enough space on the disk"),
            ErrorClass::Stop(StopReason::DiskFull)
        );
    }

    #[test]
    fn preflight_warning_detects_sig_and_n_challenge() {
        assert_eq!(
            has_preflight_repair_warning("WARNING: [youtube] id: Signature solving failed"),
            Some("Signature solving failed".to_string())
        );
        assert_eq!(
            has_preflight_repair_warning("WARNING: [youtube] id: n challenge solving failed"),
            Some("n challenge solving failed".to_string())
        );
        assert_eq!(
            has_preflight_repair_warning("WARNING: [youtube] id: Some unrelated warning"),
            None
        );
    }

    #[test]
    fn unknown_error_is_other() {
        assert_eq!(
            classify_error("ERROR: something completely unexpected happened"),
            ErrorClass::Other
        );
    }
}
