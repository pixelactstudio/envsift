//! The report UI embedded at build time (see `build.rs`).

/// Single-file report page. Inject data as
/// `<script type="application/json" id="envsift-report">…</script>`.
pub const REPORT_HTML: &str = include_str!(concat!(env!("OUT_DIR"), "/report.html"));

/// `bundled` when the full report UI was embedded, `fallback` otherwise.
pub const REPORT_UI_SOURCE: &str = env!("ENVSIFT_REPORT_UI");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_a_report_page() {
        assert!(REPORT_HTML.contains("envsift-report"));
        assert!(matches!(REPORT_UI_SOURCE, "bundled" | "fallback"));
    }
}
