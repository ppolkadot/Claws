use serde::{Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Msg(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Tauri(#[from] tauri::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
}

impl AppError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self::Msg(message.into())
    }
}

/// reqwest's top-level message ("error sending request") hides the real reason, such
/// as a TLS or DNS failure, so the whole cause chain goes into the text.
impl From<reqwest::Error> for AppError {
    fn from(error: reqwest::Error) -> Self {
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Self::Msg(message)
    }
}

/// For a wallpaper export: the next one is refused with the same words until the tool is gone.
impl From<crate::owned_process::Unsettled> for AppError {
    fn from(_: crate::owned_process::Unsettled) -> Self {
        Self::msg("Something a wallpaper export started could not be stopped and may still be running, so nothing was saved and its files were left alone. Try again in a moment. If this comes back, quit Claws from its icon in the notification area and open it again.")
    }
}

// Commands return errors to the frontend as plain strings.
impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

pub type Result<T> = std::result::Result<T, AppError>;

/// A problem no command is waiting on (such as a failed background save), shown as a toast.
pub fn notify(app: &crate::AppHandle, message: impl Into<String>) {
    use tauri::Emitter;
    let message = message.into();
    eprintln!("{message}");
    let _ = app.emit("notice", message);
}
