//! Log lines from `tracing` to the app, which writes them to logcat and keeps the latest
//! for its log screen. Panics are logged the same way.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, PoisonError, RwLock};

use tracing::field::{Field, Visit};
use tracing::{Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt as _};

use crate::output::{Output, Sink};

static SINK: RwLock<Option<Arc<dyn Sink>>> = RwLock::new(None);
static VERBOSE: AtomicBool = AtomicBool::new(false);
static INSTALL: Once = Once::new();

/// Installs the forwarding subscriber and panic hook (once per process).
pub fn install() {
    INSTALL.call_once(|| {
        let subscriber = tracing_subscriber::registry().with(Forward);
        let _ = tracing::subscriber::set_global_default(subscriber);
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            send(6, format!("panic: {panic}"));
            previous(panic);
        }));
    });
}

/// Where log lines go from now on (`None` drops them), and whether debug lines are kept.
pub fn set_sink(sink: Option<Arc<dyn Sink>>, verbose: bool) {
    VERBOSE.store(verbose, Ordering::Relaxed);
    *SINK.write().unwrap_or_else(PoisonError::into_inner) = sink;
}

fn send(priority: i32, message: String) {
    if let Some(sink) = SINK.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
        sink.send(Output::Log { priority, message });
    }
}

/// `android.util.Log` priority for a level.
pub fn priority(level: Level) -> i32 {
    match level {
        Level::ERROR => 6,
        Level::WARN => 5,
        Level::INFO => 4,
        Level::DEBUG => 3,
        Level::TRACE => 2,
    }
}

/// Whether to pass on an event: this workspace's crates at info (debug when verbose),
/// everything else at warn.
pub fn wanted(target: &str, level: Level, verbose: bool) -> bool {
    let ours = target.starts_with("carplay");
    let max = match (ours, verbose) {
        (true, true) => Level::DEBUG,
        (true, false) => Level::INFO,
        (false, _) => Level::WARN,
    };
    level <= max
}

struct Forward;

impl<S: Subscriber> Layer<S> for Forward {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let metadata = event.metadata();
        if !wanted(
            metadata.target(),
            *metadata.level(),
            VERBOSE.load(Ordering::Relaxed),
        ) {
            return;
        }
        let mut line = Line::default();
        event.record(&mut line);
        send(
            priority(*metadata.level()),
            format!("{}: {}{}", metadata.target(), line.message, line.fields),
        );
    }
}

/// The message, then `key=value` for the other fields.
#[derive(Default)]
struct Line {
    message: String,
    fields: String,
}

impl Visit for Line {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.fields, " {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.fields, " {}={value:?}", field.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_targets() {
        assert!(wanted("carplay_airplay::session", Level::INFO, false));
        assert!(!wanted("carplay_airplay::session", Level::DEBUG, false));
        assert!(wanted("carplay_airplay::session", Level::DEBUG, true));
        assert!(!wanted("mio::poll", Level::INFO, true));
        assert!(wanted("mio::poll", Level::WARN, false));
        assert_eq!(priority(Level::WARN), 5);
    }

    #[test]
    fn events_become_lines_with_fields() {
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let collected = lines.clone();
        set_sink(
            Some(Arc::new(move |output: Output| {
                if let Output::Log { priority, message } = output {
                    collected.lock().unwrap().push((priority, message));
                }
                true
            })),
            false,
        );
        let subscriber = tracing_subscriber::registry().with(Forward);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(conn = 3, peer = "AA", "link ended");
            tracing::debug!("not kept without verbose");
        });
        set_sink(None, false);
        let lines = lines.lock().unwrap();
        assert_eq!(
            *lines,
            vec![(
                5,
                "carplay_android::logging::tests: link ended conn=3 peer=AA".to_owned()
            )]
        );
    }
}
