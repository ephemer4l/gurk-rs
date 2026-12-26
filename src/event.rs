use uuid::Uuid;

use crate::signal::{Attachment, InstalledStickers};
use crate::storage::MessageId;

#[derive(Debug)]
pub enum Event {
    SentTextResult {
        message_id: MessageId,
        result: anyhow::Result<()>,
    },
    AttachmentSaved {
        message_id: MessageId,
        attachment: anyhow::Result<Attachment>,
    },
    ProfileNameResolved {
        user_id: Uuid,
        name: Option<String>,
    },
    /// An inline image preview finished loading
    ImageLoaded,
    StickerPackLoaded(anyhow::Result<InstalledStickers>),
    /// The playback of an audio file progressed or ended, or the length of a file was read
    AudioProgress,
}
