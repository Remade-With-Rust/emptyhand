//! The seam between the agent's working copy and a record of it (plan §5.1). The agent writes its files (the model
//! reads and edits them with bash) and tells a [`Record`] what it wrote, entry by entry; the command line fills the
//! seam with the encrypted store, the container binary leaves it empty and keeps files only, as upstream does.

use emptyhand_api::{Obj, Value};

pub trait Record: Send {
    /// The transcript as just written to transcript.json.
    fn transcript(&mut self, items: &[Value]);
    /// The meta as just written to .state/meta.json.
    fn meta(&mut self, meta: &Obj);
    /// One journal entry, as just appended to log/journal.jsonl.
    fn journal(&mut self, entry: &Obj);
    /// What went wrong last, once: the agent logs it. A record that fails never fails the turn: the working copy
    /// is written first and stays the copy the next turn reads.
    fn take_error(&mut self) -> Option<String> {
        None
    }
}
