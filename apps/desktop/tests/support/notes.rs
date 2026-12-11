//! The system's notifications as a test sees them: what the app asked of
//! the system, what it took away, and the system's answers.

use nsh_core::notifications::NotificationCommand;
use nsh_core::{Command, EventKind, EventPayload, PayloadValue, ROOT_ID};
use nsh_testing::Headless;

/// What the app asked the system so far: permissions and notes.
pub fn asked(app: &Headless) -> Vec<NotificationCommand> {
    (app.screen().commands().iter())
        .filter_map(|(_, c)| match c {
            Command::Notification(
                n @ (NotificationCommand::Permission { .. } | NotificationCommand::Show { .. }),
            ) => Some(n.clone()),
            _ => None,
        })
        .collect()
}

/// The system's answer about notifications, as a platform sends it.
pub fn answer(app: &mut Headless, entries: Vec<(&'static str, PayloadValue)>) {
    app.engine().control().dispatch_event(
        ROOT_ID,
        EventKind::Notification,
        EventPayload::Map(entries),
    );
}

/// The notes the app took away, by id.
pub fn closed(app: &Headless) -> Vec<String> {
    (app.screen().commands().iter())
        .filter_map(|(_, c)| match c {
            Command::Notification(NotificationCommand::Close(id)) => Some(id.clone()),
            _ => None,
        })
        .collect()
}
