//! Clipboard text with the computer, over the clipboard channel (MS-RDPECLIP).
//!
//! The channel calls its backend from inside the session's processing of a
//! server message, where nothing can be sent; so the backend here only
//! notes what happened, and the session acts on the notes as soon as the
//! processing returns ([`take`]). Text is the one format exchanged, as
//! `CF_UNICODETEXT`. A remote copy is fetched at once, so the local
//! clipboard follows the computer's as the user would expect; a local copy
//! is announced, and its text sent when Windows asks for it (when something
//! there pastes).

use std::sync::{Arc, Mutex};

use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
    FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
};

/// The largest clipboard message accepted from the computer: text up to
/// 8 MiB of UTF-16, which is more than anyone copies on purpose.
const MAX_MESSAGE: usize = 8 << 20;

/// What the backend noted, for the session to act on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// The channel is up and asks what our clipboard holds.
    AnnounceLocal,
    /// Something was copied on the computer, as text.
    RemoteCopiedText,
    /// The text of a remote copy arrived.
    RemoteText(String),
    /// Windows asks for the text we announced.
    LocalTextRequested,
    /// Windows asks for a format we did not announce.
    UnknownFormatRequested,
}

#[derive(Debug)]
pub(crate) struct Backend {
    notes: Arc<Mutex<Vec<Note>>>,
}

impl Backend {
    pub(crate) fn new() -> (Self, Arc<Mutex<Vec<Note>>>) {
        let notes = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                notes: Arc::clone(&notes),
            },
            notes,
        )
    }

    fn note(&self, note: Note) {
        self.notes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(note);
    }
}

/// The notes taken since last asked.
pub(crate) fn take(notes: &Mutex<Vec<Note>>) -> Vec<Note> {
    std::mem::take(&mut *notes.lock().unwrap_or_else(|e| e.into_inner()))
}

/// What we offer when the local clipboard holds text.
pub(crate) fn text_formats() -> [ClipboardFormat; 1] {
    [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]
}

impl ironrdp_core::AsAny for Backend {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
}

impl CliprdrBackend for Backend {
    fn max_message_size(&self) -> Option<usize> {
        Some(MAX_MESSAGE)
    }

    fn temporary_directory(&self) -> &str {
        // Files are not exchanged.
        ""
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {}

    fn on_request_format_list(&mut self) {
        self.note(Note::AnnounceLocal);
    }

    fn on_process_negotiated_capabilities(
        &mut self,
        _capabilities: ClipboardGeneralCapabilityFlags,
    ) {
    }

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let text = available_formats
            .iter()
            .any(|format| format.id() == ClipboardFormatId::CF_UNICODETEXT);
        if text {
            self.note(Note::RemoteCopiedText);
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        if request.format == ClipboardFormatId::CF_UNICODETEXT {
            self.note(Note::LocalTextRequested);
        } else {
            self.note(Note::UnknownFormatRequested);
        }
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() {
            return;
        }
        if let Ok(text) = response.to_unicode_string() {
            self.note(Note::RemoteText(text));
        }
    }

    fn on_file_contents_request(&mut self, _request: FileContentsRequest) {}

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}

    fn on_lock(&mut self, _data_id: LockDataId) {}

    fn on_unlock(&mut self, _data_id: LockDataId) {}
}
