//! Gateway session store wrapper; pure transcript/record helpers live in `multicc_cli_runner::store`.

use std::path::Path;

use multicc_core::{
    js::{JsString, JsValue as V},
    session_records::SessionRecords,
};

use super::lifecycle;

pub use multicc_cli_runner::store::*;

pub fn update_record(
    owner: &SessionRecords,
    session: &str,
    apply: impl FnOnce(&mut V),
) -> Result<V, String> {
    lifecycle::transact_session(owner, "chat.update-session", session, |tables| {
        let record = tables
            .sessions
            .get_mut(&JsString::from(session))
            .filter(|record| public_chat(record))
            .ok_or("chat session disappeared before update")?;
        apply(record);
        Ok(record.clone())
    })
}

pub fn restore(
    owner: &SessionRecords,
    root: &Path,
    home: &Path,
    package: &Path,
    session: &str,
) -> Result<Stored, String> {
    restore_with(
        owner,
        root,
        home,
        package,
        session,
        |owner, session, apply| update_record(owner, session, |record| apply(record)),
    )
}
