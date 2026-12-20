use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::time::{Duration, UNIX_EPOCH};

use crate::boundary::host::{CommandOutcome, CommandSpec, TimeoutClass};
use crate::design::Fact;
use crate::diagnostics::{DiagnosticKind, Error, ErrorId, Result};
use crate::i18n::{Catalog, Locale};
use crate::msg;
use crate::testing::command::{outcome, outcome_with_stderr};
use crate::testing::host::AnsweredHost;
use crate::testing::outcome::{Checked, Refused, Required};
use crate::testing::recorded_output::RecordedOutput;
use crate::testing::scripted_clock::ScriptedClock;
use crate::time::{Clock, Moment};

use super::list_retrying;

const UNAVAILABLE: &str = "error: docker login service unavailable: temporary network failure";
const RESUME_HOLDOFF: &str = "error: list sandboxes: list local runtimes: docker login service unavailable: within the post-resume hold-off window docker session could not be refreshed due to a network issue; this should resolve automatically, try again shortly";

#[derive(Clone, Copy)]
enum Reply {
    Listing(&'static str),
    ListingWithNotice,
    Failed(&'static str),
    Timeout,
    Canceled,
    Missing,
}

struct Host<'a> {
    clock: &'a ScriptedClock,
    replies: RefCell<VecDeque<Reply>>,
    calls: RefCell<Vec<(Moment, CommandSpec)>>,
    wake: Option<String>,
    helpers: RefCell<Vec<CommandSpec>>,
}

impl<'a> Host<'a> {
    fn new(clock: &'a ScriptedClock, replies: &[Reply]) -> Host<'a> {
        Host {
            clock,
            replies: RefCell::new(replies.iter().copied().collect()),
            calls: RefCell::new(Vec::new()),
            wake: None,
            helpers: RefCell::new(Vec::new()),
        }
    }

    fn with_remaining(mut self, remaining: Duration) -> Checked<Self> {
        let wake = self.clock.wall() - (Duration::from_secs(120) - remaining);
        let epoch = wake.duration_since(UNIX_EPOCH).required()?;
        self.wake = Some(format!(
            "{{ sec = {}, usec = {} }} Wed Sep 23 10:15:01 2026\n",
            epoch.as_secs(),
            epoch.subsec_micros()
        ));
        Ok(self)
    }
}

impl AnsweredHost for Host<'_> {
    fn has_command(&self, _program: &str) -> bool {
        true
    }

    fn answer(&self, spec: &CommandSpec) -> Result<CommandOutcome> {
        if spec.program != "sbx" {
            self.helpers.borrow_mut().push(spec.clone());
            return Ok(match spec.program.as_str() {
                "sysctl" => outcome(spec, 0, self.wake.as_deref().unwrap_or("")),
                "date" => outcome(spec, 0, "19:16:01\n"),
                _ => outcome(spec, 1, ""),
            });
        }
        self.calls
            .borrow_mut()
            .push((self.clock.now(), spec.clone()));
        let reply = self
            .replies
            .borrow_mut()
            .pop_front()
            .unwrap_or(Reply::Listing("[]"));
        match reply {
            Reply::Listing(output) => Ok(outcome(spec, 0, output)),
            Reply::ListingWithNotice => Ok(outcome_with_stderr(
                spec,
                0,
                "[]",
                "Docker Sandboxes Update Available\nRun it now? [y/N]",
            )),
            Reply::Failed(stderr) => Ok(outcome_with_stderr(spec, 1, "", stderr)),
            Reply::Timeout => {
                self.clock.advance(Duration::from_secs(10));
                Err(Error::new(
                    ErrorId::ExternalCommandTimeout,
                    msg!(
                        "error-external-command-timeout",
                        program = "sbx",
                        seconds = 10
                    ),
                ))
            }
            Reply::Canceled => Err(Error::Canceled),
            Reply::Missing => Err(Error::new(
                ErrorId::ExternalCommandNotFound,
                msg!("error-external-command-not-found", program = "sbx"),
            )),
        }
    }
}

fn probe(
    host: &Host<'_>,
    progress: &mut RecordedOutput,
) -> Result<Vec<crate::boundary::host::protocol::SandboxEntry>> {
    list_retrying(host, TimeoutClass::Probe, host.clock, progress, &|| false)
}

#[test]
fn a_successful_listing_ignores_update_notices_on_stderr() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(&clock, &[Reply::ListingWithNotice]);
    assert!(
        probe(&host, &mut RecordedOutput::new())
            .required()?
            .is_empty()
    );
    assert_eq!(host.calls.borrow().len(), 1);
    assert!(host.helpers.borrow().is_empty());
    Ok(())
}

#[test]
fn resume_holdoff_stops_after_one_call_without_waiting_for_a_later_success() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(
        &clock,
        &[Reply::Failed(RESUME_HOLDOFF), Reply::Listing("[]")],
    );
    let mut progress = RecordedOutput::new();
    let error = probe(&host, &mut progress).refused_because("the host just woke up")?;
    let diagnostic = error.diagnostics().first().required()?;
    assert_eq!(diagnostic.id, ErrorId::SbxLoginResumeHoldoff);
    assert_eq!(diagnostic.kind, DiagnosticKind::Notice);
    assert_eq!(
        diagnostic.external.as_ref().required()?.stderr,
        RESUME_HOLDOFF.as_bytes()
    );
    assert_eq!(host.calls.borrow().len(), 1);
    assert_eq!(host.replies.borrow().len(), 1);
    assert!(clock.slept.borrow().is_empty());
    assert!(progress.steps.is_empty());
    Ok(())
}

#[test]
fn resume_holdoff_also_stops_when_it_follows_another_transient_failure() -> Checked {
    for first in [
        Reply::Timeout,
        Reply::Failed(UNAVAILABLE),
        Reply::Listing("{"),
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(
            &clock,
            &[first, Reply::Failed(RESUME_HOLDOFF), Reply::Listing("[]")],
        );
        let mut progress = RecordedOutput::new();
        let error = probe(&host, &mut progress).refused_because("recovery requires time")?;
        assert_eq!(error.first_id(), Some(ErrorId::SbxLoginResumeHoldoff));
        assert_eq!(host.calls.borrow().len(), 2);
        assert_eq!(host.replies.borrow().len(), 1);
        assert_eq!(progress.steps.len(), 1);
        let expected = if matches!(first, Reply::Timeout) {
            11
        } else {
            1
        };
        assert_eq!(
            clock.now(),
            Moment::since_origin(Duration::from_secs(expected))
        );
    }
    Ok(())
}

#[test]
fn a_short_resume_holdoff_waits_only_the_remaining_time_and_continues() -> Checked {
    for remaining in [
        Duration::from_micros(1),
        Duration::from_secs(18),
        Duration::from_micros(29_999_999),
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(
            &clock,
            &[Reply::Failed(RESUME_HOLDOFF), Reply::Listing("[]")],
        )
        .with_remaining(remaining)?;
        let mut progress = RecordedOutput::new();
        probe(&host, &mut progress).required()?;
        assert_eq!(clock.now(), Moment::since_origin(remaining));
        let calls = host.calls.borrow();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, clock.now());
        assert_eq!(calls[1].1.timeout, TimeoutClass::Probe);
        assert_eq!(host.helpers.borrow().len(), 1, "no date query when waiting");
        assert_eq!(progress.steps.len(), 1);
        for (locale, expected) in [(Locale::En, "Connecting…"), (Locale::Ja, "接続中…")] {
            assert_eq!(
                Catalog::new(locale).format(&progress.steps[0]).required()?,
                expected
            );
        }
    }
    Ok(())
}

#[test]
fn thirty_seconds_or_longer_returns_the_local_retry_time_without_waiting() -> Checked {
    for remaining in [30, 75, 120] {
        let clock = ScriptedClock::default();
        let host = Host::new(
            &clock,
            &[Reply::Failed(RESUME_HOLDOFF), Reply::Listing("[]")],
        )
        .with_remaining(Duration::from_secs(remaining))?;
        let mut progress = RecordedOutput::new();
        let error = probe(&host, &mut progress).refused_because("the wait is too long")?;
        let diagnostic = error.diagnostics().first().required()?;
        assert_eq!(diagnostic.id, ErrorId::SbxLoginResumeHoldoff);
        assert_eq!(diagnostic.kind, DiagnosticKind::Notice);
        assert_eq!(host.calls.borrow().len(), 1);
        assert!(clock.slept.borrow().is_empty());
        assert!(progress.steps.is_empty());
        for (locale, expected) in [
            (
                Locale::En,
                "Docker Sandboxes pauses authentication refresh for 120 seconds after the host wakes up. Try again around 19:16:01.",
            ),
            (
                Locale::Ja,
                "Docker Sandboxesにはホスト復帰後120秒の制限があります。19:16:01頃に再実行してください。",
            ),
        ] {
            assert_eq!(
                Catalog::new(locale)
                    .format(&diagnostic.description)
                    .required()?,
                expected
            );
        }
        let helpers = host.helpers.borrow();
        assert_eq!(helpers[0].args, ["-n", "kern.waketime"]);
        let until = (clock.wall() + Duration::from_secs(remaining))
            .duration_since(UNIX_EPOCH)
            .required()?
            .as_secs()
            .to_string();
        assert_eq!(helpers[1].args, ["-r", &until, "+%H:%M:%S"]);
    }
    Ok(())
}

#[test]
fn the_post_resume_check_never_starts_another_retry_budget() -> Checked {
    for (last, expected) in [
        (
            Reply::Failed(RESUME_HOLDOFF),
            ErrorId::SbxLoginResumeHoldoff,
        ),
        (Reply::Failed(UNAVAILABLE), ErrorId::ExternalCommandFailed),
        (Reply::Timeout, ErrorId::ExternalCommandTimeout),
        (Reply::Listing("{"), ErrorId::ExternalOutputUnparseable),
        (
            Reply::Failed("user is not authenticated to Docker"),
            ErrorId::SbxLoginMissing,
        ),
        (Reply::Missing, ErrorId::ExternalCommandNotFound),
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(
            &clock,
            &[Reply::Failed(RESUME_HOLDOFF), last, Reply::Listing("[]")],
        )
        .with_remaining(Duration::from_secs(18))?;
        let mut progress = RecordedOutput::new();
        let error = probe(&host, &mut progress).refused_because("only one check after waiting")?;
        assert_eq!(error.first_id(), Some(expected));
        assert_eq!(host.calls.borrow().len(), 2);
        assert_eq!(host.helpers.borrow().len(), 1);
        assert_eq!(
            clock.slept.borrow().iter().sum::<Duration>(),
            Duration::from_secs(18)
        );
        assert_eq!(progress.steps.len(), 1);
    }
    Ok(())
}

#[test]
fn a_resume_holdoff_can_follow_the_third_ordinary_attempt_without_resetting_retries() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(
        &clock,
        &[
            Reply::Failed(UNAVAILABLE),
            Reply::Listing("{"),
            Reply::Failed(RESUME_HOLDOFF),
            Reply::Listing("[]"),
        ],
    )
    .with_remaining(Duration::from_secs(18))?;
    let mut progress = RecordedOutput::new();
    probe(&host, &mut progress).required()?;
    assert_eq!(host.calls.borrow().len(), 4);
    assert_eq!(clock.now(), Moment::since_origin(Duration::from_secs(18)));
    assert_eq!(progress.steps.len(), 3);
    assert_eq!(progress.steps[2].id, "progress-login-connecting");
    Ok(())
}

#[test]
fn resume_wait_and_the_following_check_can_be_canceled() -> Checked {
    for cancel_after in [
        Duration::ZERO,
        Duration::from_millis(100),
        Duration::from_secs(18),
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(
            &clock,
            &[Reply::Failed(RESUME_HOLDOFF), Reply::Listing("[]")],
        )
        .with_remaining(Duration::from_secs(18))?;
        let error = list_retrying(
            &host,
            TimeoutClass::Probe,
            &clock,
            &mut RecordedOutput::new(),
            &|| clock.now() >= Moment::since_origin(cancel_after),
        )
        .refused_because("the user canceled")?;
        assert_eq!(error, Error::Canceled);
        assert_eq!(
            host.calls.borrow().len(),
            usize::from(!cancel_after.is_zero())
        );
    }
    let clock = ScriptedClock::default();
    let host = Host::new(&clock, &[Reply::Failed(RESUME_HOLDOFF), Reply::Canceled])
        .with_remaining(Duration::from_secs(18))?;
    assert_eq!(
        probe(&host, &mut RecordedOutput::new()).refused_because("the check was canceled")?,
        Error::Canceled
    );
    assert_eq!(host.calls.borrow().len(), 2);
    Ok(())
}

#[test]
fn a_lifecycle_resume_recheck_also_uses_the_short_probe_timeout() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(
        &clock,
        &[Reply::Failed(RESUME_HOLDOFF), Reply::Listing("[]")],
    )
    .with_remaining(Duration::from_secs(18))?;
    list_retrying(
        &host,
        TimeoutClass::SandboxLifecycle,
        &clock,
        &mut RecordedOutput::new(),
        &|| false,
    )
    .required()?;
    let calls = host.calls.borrow();
    assert_eq!(calls[0].1.timeout, TimeoutClass::SandboxLifecycle);
    assert_eq!(calls[1].1.timeout, TimeoutClass::Probe);
    Ok(())
}

#[test]
fn cancellation_around_wake_observation_stops_even_when_the_wake_time_is_unknown() -> Checked {
    for known in [false, true] {
        for cancel_on in [2, 3] {
            let clock = ScriptedClock::default();
            let mut host = Host::new(&clock, &[Reply::Failed(RESUME_HOLDOFF)]);
            if known {
                host = host.with_remaining(Duration::from_secs(18))?;
            }
            let polls = Cell::new(0);
            let error = list_retrying(
                &host,
                TimeoutClass::Probe,
                &clock,
                &mut RecordedOutput::new(),
                &|| {
                    polls.set(polls.get() + 1);
                    polls.get() >= cancel_on
                },
            )
            .refused_because("cancellation takes priority over optional observations")?;
            assert_eq!(error, Error::Canceled);
            assert_eq!(host.calls.borrow().len(), 1);
            assert_eq!(host.helpers.borrow().len(), usize::from(cancel_on == 3));
            assert!(clock.slept.borrow().is_empty());
        }
    }
    Ok(())
}

#[test]
fn transient_failures_and_truncated_json_share_three_attempts_with_exponential_backoff() -> Checked
{
    for replies in [
        [
            Reply::Failed(UNAVAILABLE),
            Reply::Failed(UNAVAILABLE),
            Reply::Listing("[]"),
        ],
        [
            Reply::Failed(UNAVAILABLE),
            Reply::Listing("{"),
            Reply::Listing("[]"),
        ],
        [
            Reply::Listing("{"),
            Reply::Failed(UNAVAILABLE),
            Reply::Listing("[]"),
        ],
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(&clock, &replies);
        let mut progress = RecordedOutput::new();
        probe(&host, &mut progress).required()?;
        let calls = host.calls.borrow();
        assert_eq!(calls.len(), 3);
        assert_eq!(
            calls
                .iter()
                .map(|(at, _)| at.since(Moment::since_origin(Duration::ZERO)))
                .collect::<Vec<_>>(),
            [
                Duration::ZERO,
                Duration::from_secs(1),
                Duration::from_secs(3)
            ]
        );
        assert!(
            calls
                .iter()
                .all(|(_, spec)| spec.timeout.duration() == Some(Duration::from_secs(10)))
        );
        assert_eq!(progress.steps.len(), 2);
        assert!(
            host.helpers.borrow().is_empty(),
            "ordinary failures do not inspect wake time"
        );
        assert!(progress.steps[0].args.contains(&("attempt", "2".into())));
        assert!(progress.steps[0].args.contains(&("seconds", "1".into())));
        assert!(progress.steps[1].args.contains(&("attempt", "3".into())));
        assert!(progress.steps[1].args.contains(&("seconds", "2".into())));
    }
    Ok(())
}

#[test]
fn three_timeouts_take_at_most_33_seconds_and_report_the_attempts() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(&clock, &[Reply::Timeout; 3]);
    let mut progress = RecordedOutput::new();
    let error = probe(&host, &mut progress).refused_because("all three attempts timed out")?;
    assert_eq!(host.calls.borrow().len(), 3);
    assert_eq!(clock.now(), Moment::since_origin(Duration::from_secs(33)));
    assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandTimeout));
    assert_eq!(
        progress
            .steps
            .iter()
            .map(|message| message.id)
            .collect::<Vec<_>>(),
        ["progress-retry-login-timeout"; 2]
    );
    assert!(error.diagnostics()[0].facts.iter().any(|fact| matches!(fact, Fact::Translated { value, .. } if value.id == "sbx-probe-attempts" && value.args.contains(&("attempts", "3".into())))));
    Ok(())
}

#[test]
fn a_timeout_can_recover_and_a_truncated_listing_cannot_start_a_second_retry_budget() -> Checked {
    for replies in [
        [Reply::Timeout, Reply::Listing("{"), Reply::Listing("[]")],
        [Reply::Listing("{"), Reply::Timeout, Reply::Listing("{")],
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(&clock, &replies);
        let result = probe(&host, &mut RecordedOutput::new());
        assert_eq!(host.calls.borrow().len(), 3);
        match replies[2] {
            Reply::Listing("[]") => {
                result.required()?;
            }
            _ => {
                assert_eq!(
                    result
                        .refused_because("the shared budget is exhausted")?
                        .first_id(),
                    Some(ErrorId::ExternalOutputUnparseable)
                );
            }
        }
    }
    Ok(())
}

#[test]
fn permanent_failures_and_cancellation_do_not_retry() -> Checked {
    for reply in [
        Reply::Failed("401 Unauthorized: user is not authenticated to Docker"),
        Reply::Failed("401 Unauthorized: docker login service unavailable: post-resume hold-off"),
        Reply::Failed("403 Forbidden: docker login service unavailable"),
        Reply::Failed("503 Service Unavailable: another service"),
        Reply::Failed("Docker Sandboxes Update Available"),
        Reply::Failed("permission denied"),
        Reply::Missing,
        Reply::Canceled,
        Reply::Listing("null"),
        Reply::Listing("not JSON"),
        Reply::Listing("[]\nDocker Sandboxes Update Available"),
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(&clock, &[reply]);
        let mut progress = RecordedOutput::new();
        probe(&host, &mut progress).refused_because("this failure is not temporary")?;
        assert_eq!(host.calls.borrow().len(), 1);
        assert!(host.helpers.borrow().is_empty());
        assert!(clock.slept.borrow().is_empty());
        assert!(progress.steps.is_empty());
    }
    Ok(())
}

#[test]
fn recovery_on_the_second_attempt_does_not_wait_again() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(&clock, &[Reply::Failed(UNAVAILABLE), Reply::Listing("[]")]);
    probe(&host, &mut RecordedOutput::new()).required()?;
    assert_eq!(host.calls.borrow().len(), 2);
    assert_eq!(clock.now(), Moment::since_origin(Duration::from_secs(1)));
    Ok(())
}

#[test]
fn a_later_authentication_failure_stops_with_the_latest_stderr() -> Checked {
    let clock = ScriptedClock::default();
    let host = Host::new(
        &clock,
        &[
            Reply::Failed(UNAVAILABLE),
            Reply::Failed("user is not authenticated to Docker"),
        ],
    );
    let error =
        probe(&host, &mut RecordedOutput::new()).refused_because("signing in is necessary")?;
    assert_eq!(error.first_id(), Some(ErrorId::SbxLoginMissing));
    assert_eq!(host.calls.borrow().len(), 2);
    assert_eq!(
        error.diagnostics()[0].external.as_ref().required()?.stderr,
        b"user is not authenticated to Docker"
    );
    Ok(())
}

#[test]
fn an_unavailable_service_stops_after_three_attempts_and_later_cancellation_stays_canceled()
-> Checked {
    for last in [Reply::Failed(UNAVAILABLE), Reply::Canceled] {
        let clock = ScriptedClock::default();
        let host = Host::new(
            &clock,
            &[Reply::Failed(UNAVAILABLE), Reply::Listing("{"), last],
        );
        let error =
            probe(&host, &mut RecordedOutput::new()).refused_because("the third attempt failed")?;
        assert_eq!(host.calls.borrow().len(), 3);
        if let Reply::Canceled = last {
            assert_eq!(error, Error::Canceled);
        } else {
            assert_eq!(error.first_id(), Some(ErrorId::ExternalCommandFailed));
            assert_eq!(
                error.diagnostics()[0].external.as_ref().required()?.stderr,
                UNAVAILABLE.as_bytes()
            );
        }
    }
    Ok(())
}

#[test]
fn cancellation_before_an_attempt_or_during_backoff_starts_no_more_commands() -> Checked {
    for cancel_after in [
        Duration::ZERO,
        Duration::from_millis(100),
        Duration::from_secs(1),
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(&clock, &[Reply::Failed(UNAVAILABLE)]);
        let error = list_retrying(
            &host,
            TimeoutClass::Probe,
            &clock,
            &mut RecordedOutput::new(),
            &|| clock.now() >= Moment::since_origin(cancel_after),
        )
        .refused_because("the user canceled")?;
        assert_eq!(error, Error::Canceled);
        assert_eq!(
            host.calls.borrow().len(),
            usize::from(!cancel_after.is_zero())
        );
    }
    Ok(())
}

#[test]
fn lifecycle_observation_does_not_retry_transient_service_errors() -> Checked {
    for reply in [Reply::Timeout, Reply::Failed(UNAVAILABLE)] {
        let clock = ScriptedClock::default();
        let host = Host::new(&clock, &[reply]);
        list_retrying(
            &host,
            TimeoutClass::SandboxLifecycle,
            &clock,
            &mut RecordedOutput::new(),
            &|| false,
        )
        .refused_because("only the preflight probe retries these failures")?;
        assert_eq!(host.calls.borrow().len(), 1);
        assert!(clock.slept.borrow().is_empty());
    }
    Ok(())
}

#[test]
fn retry_messages_render_the_reason_and_delay_in_both_languages() -> Checked {
    for replies in [
        [
            Reply::Timeout,
            Reply::Failed(UNAVAILABLE),
            Reply::Listing("[]"),
        ],
        [
            Reply::Listing("{"),
            Reply::Listing("[]"),
            Reply::Listing("[]"),
        ],
    ] {
        let clock = ScriptedClock::default();
        let host = Host::new(&clock, &replies);
        let mut progress = RecordedOutput::new();
        probe(&host, &mut progress).required()?;
        for locale in [Locale::En, Locale::Ja] {
            for message in &progress.steps {
                let text = Catalog::new(locale).format(message).required()?;
                assert!(text.contains('2') || text.contains('3'), "{text}");
                assert!(!text.contains("external-command"), "{text}");
            }
        }
    }
    Ok(())
}
