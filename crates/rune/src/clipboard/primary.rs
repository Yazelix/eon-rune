//! Independent primary-selection requests; never alias the regular clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectionKey {
    pub path: Option<String>,
    pub anchor: usize,
    pub focus: usize,
    pub far: Option<String>,
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Export {
    Explicit(String),
    Automatic {
        selection: SelectionKey,
        text: Option<String>,
    },
}

impl From<Export> for super::Request {
    fn from(export: Export) -> Self {
        match export {
            Export::Automatic { text: None, .. } => Self::ClearPrimary,
            Export::Automatic {
                text: Some(text), ..
            }
            | Export::Explicit(text) => Self::WritePrimary(text),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Requests {
    pub copy: Option<Export>,
    pub paste: Option<Option<String>>,
}

impl std::fmt::Debug for Requests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrimaryRequests").finish_non_exhaustive()
    }
}

impl crate::Tx {
    /// Export a non-secret text selection on Linux. Other platforms ignore this request.
    pub fn copy_primary(&mut self, text: impl Into<String>) {
        if cfg!(target_os = "linux") {
            self.cold_mut().primary.copy = Some(Export::Explicit(text.into()));
        }
    }

    /// Read Linux's primary selection asynchronously into the focused paste target.
    /// A terminal can blur the field and call this from its explicit middle-button handler.
    pub fn request_primary_paste(&mut self) {
        if cfg!(target_os = "linux") {
            self.cold_mut().primary.paste = Some(None);
        }
    }
}
