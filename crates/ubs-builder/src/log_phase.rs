// SPDX-License-Identifier: Apache-2.0

//! Plain-text phase records shared by the worker and the native builder.
//!
//! Each record occupies one line prefixed by `[ubs-phase]`. Fields are
//! space-delimited `key=value` pairs. Component, format and provider are
//! trusted ASCII tokens. `msg` and `command` are JSON strings. Optional fields
//! are omitted when unknown; in particular, an infrastructure failure need
//! not have a process exit code. A leading newline separates the record from
//! tool output that did not end with a newline.
//!
//! These records are for navigation and diagnostics, not trusted outcome
//! evidence: arbitrary tool output shares the same text stream.

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use ubs_proto::builder::v1::RecipeFormat;

const BANNER: &str = "========================================================================";

/// Stable names used by phase readers.
#[derive(Debug, Clone, Copy)]
pub enum Phase {
    ProviderPrepare,
    InputsFetch,
    BuildrootInit,
    PackageBuild,
    PostCheck,
    ArtifactsCollect,
}

impl Phase {
    const fn name(self) -> &'static str {
        match self {
            Self::ProviderPrepare => "provider_prepare",
            Self::InputsFetch => "inputs_fetch",
            Self::BuildrootInit => "buildroot_init",
            Self::PackageBuild => "package_build",
            Self::PostCheck => "post_check",
            Self::ArtifactsCollect => "artifacts_collect",
        }
    }
}

/// The stable text name for a native recipe format.
#[must_use]
pub const fn format_name(format: RecipeFormat) -> &'static str {
    match format {
        RecipeFormat::Rpm => "rpm",
        RecipeFormat::Debian => "debian",
        RecipeFormat::Arch => "arch",
        RecipeFormat::Alpine => "alpine",
        RecipeFormat::Unspecified => "unknown",
    }
}

/// Trusted metadata for work about to begin. Do not put recipe-controlled
/// strings, paths or arguments in phase metadata.
#[derive(Debug, Clone, Copy)]
pub struct Label {
    pub phase: Phase,
    pub source: &'static str,
    pub format: &'static str,
    pub provider: Option<&'static str>,
    pub command: Option<&'static str>,
    pub message: &'static str,
}

impl Label {
    fn header(self, line: &mut String, event: &str) {
        let _ = write!(
            line,
            "[ubs-phase] event={event} phase={} source={} format={}",
            self.phase.name(),
            self.source,
            self.format
        );
        if let Some(provider) = self.provider {
            let _ = write!(line, " provider={provider}");
        }
    }

    /// Open a phase and render its banner and start record as one log write.
    #[must_use]
    pub fn start(self) -> (Span, String) {
        let mut line = String::with_capacity(320);
        let _ = write!(line, "\n{BANNER}\n");
        self.header(&mut line, "start");
        if let Some(command) = self.command {
            line.push_str(" command=");
            quote(&mut line, command);
        }
        line.push_str(" msg=");
        quote(&mut line, self.message);
        let _ = writeln!(line, "\n{BANNER}");
        (
            Span {
                label: self,
                started: Instant::now(),
            },
            line,
        )
    }

    /// Render the end of an externally observed phase. Omit the duration if
    /// its start or end time could not be observed.
    #[must_use]
    pub fn finish_after(
        self,
        success: bool,
        duration: Option<Duration>,
        exit_code: Option<i32>,
        signal: Option<i32>,
    ) -> String {
        let mut line = String::with_capacity(160);
        line.push('\n');
        self.header(&mut line, "end");
        let status = if success { "ok" } else { "failed" };
        let _ = write!(line, " status={status}");
        if let Some(duration) = duration {
            let _ = write!(line, " duration_ms={}", duration.as_millis());
        }
        if let Some(code) = exit_code {
            let _ = write!(line, " exit_code={code}");
        }
        if let Some(signal) = signal {
            let _ = write!(line, " signal={signal}");
        }
        line.push('\n');
        line
    }
}

/// A phase that has started and has yet to emit its end record.
#[derive(Debug)]
pub struct Span {
    label: Label,
    started: Instant,
}

impl Span {
    /// Render the end record without inferring an exit code from the outcome.
    #[must_use]
    pub fn finish(self, success: bool, exit_code: Option<i32>, signal: Option<i32>) -> String {
        self.label
            .finish_after(success, Some(self.started.elapsed()), exit_code, signal)
    }
}

fn quote(line: &mut String, text: &str) {
    line.push('"');
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                line.push('\\');
                line.push(ch);
            }
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(line, "\\u{:04x}", u32::from(ch));
            }
            ch if ch.is_control() => {
                let _ = write!(line, "\\u{:04x}", u32::from(ch));
            }
            ch => line.push(ch),
        }
    }
    line.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: Label = Label {
        phase: Phase::PackageBuild,
        source: "rpmbuild",
        format: "rpm",
        provider: Some("podman"),
        command: Some("rpmbuild -ba"),
        message: "构建 \"RPM\"\\\n\u{1b}\u{85}",
    };

    #[test]
    fn phase_records_are_line_delimited_utf8_with_json_strings() {
        let (_, record) = BUILD.start();
        let expected = "[ubs-phase] event=start phase=package_build source=rpmbuild format=rpm \
            provider=podman command=\"rpmbuild -ba\" \
            msg=\"构建 \\\"RPM\\\"\\\\\\u000a\\u001b\\u0085\"";
        assert_eq!(record, format!("\n{BANNER}\n{expected}\n{BANNER}\n"));
        let (_, message) = expected.split_once(" msg=").unwrap();
        assert_eq!(
            serde_json::from_str::<String>(message).unwrap(),
            BUILD.message
        );
    }

    #[test]
    fn end_reports_monotonic_elapsed_time_and_only_observed_process_status() {
        let end = |success, exit_code, signal| {
            Span {
                label: BUILD,
                started: Instant::now() - std::time::Duration::from_millis(42),
            }
            .finish(success, exit_code, signal)
        };
        let prefix = "\n[ubs-phase] event=end phase=package_build source=rpmbuild format=rpm provider=podman";
        for (record, status, suffix) in [
            (end(true, Some(0), None), "ok", " exit_code=0\n"),
            (end(false, Some(7), None), "failed", " exit_code=7\n"),
            (end(false, None, Some(9)), "failed", " signal=9\n"),
            (end(false, None, None), "failed", "\n"),
        ] {
            let fields = record
                .strip_prefix(&format!("{prefix} status={status} duration_ms="))
                .unwrap()
                .strip_suffix(suffix)
                .unwrap();
            assert!(fields.parse::<u128>().unwrap() >= 42);
        }
        assert_eq!(
            BUILD.finish_after(false, None, None, None),
            format!("{prefix} status=failed\n")
        );
    }
}
