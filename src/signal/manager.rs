//! Abstraction of a Signal client

use std::path::PathBuf;
use std::pin::Pin;

use async_trait::async_trait;
use presage::libsignal_service::content::Content;
use presage::libsignal_service::sender::AttachmentSpec;
use presage::model::contacts::Contact;
use presage::model::groups::Group;
use presage::proto::AttachmentPointer;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_stream::Stream;
use uuid::Uuid;

use crate::data::{Channel, GroupData, Message};
use crate::receipt::Receipt;

use super::{GroupMasterKeyBytes, ProfileKeyBytes};

/// Abstract functionalities of Signal required by the app, that is, dependency inversion
#[async_trait(?Send)]
pub trait SignalManager {
    fn clone_boxed(&self) -> Box<dyn SignalManager>;

    fn user_id(&self) -> Uuid;

    async fn resolve_group(
        &mut self,
        master_key_bytes: GroupMasterKeyBytes,
    ) -> anyhow::Result<ResolvedGroup>;

    /// Downloads and saves an attachment in the background.
    fn save_attachment(
        &self,
        attachment_pointer: AttachmentPointer,
    ) -> oneshot::Receiver<anyhow::Result<Attachment>>;

    fn send_receipt(&self, sender_uuid: Uuid, timestamps: Vec<u64>, receipt: Receipt);

    fn send_text(
        &self,
        channel: &Channel,
        timestamp: u64,
        text: String,
        quote_message: Option<&Message>,
        edit_message_timestamp: Option<u64>,
        attachments: Vec<(AttachmentSpec, Vec<u8>)>,
    ) -> (Message, oneshot::Receiver<anyhow::Result<()>>);

    fn send_sticker(
        &self,
        channel: &Channel,
        timestamp: u64,
        sticker: &Sticker,
        quote_message: Option<&Message>,
    ) -> (Message, oneshot::Receiver<anyhow::Result<()>>);

    /// Loads one of the installed sticker packs that are not among the `known` ones, in the
    /// background.
    fn load_sticker_pack(
        &self,
        known: Vec<Vec<u8>>,
    ) -> oneshot::Receiver<anyhow::Result<InstalledStickers>>;

    /// Asks the primary device for the sticker packs that are installed there.
    ///
    /// They are downloaded and installed when the answer is received.
    fn request_sticker_packs(&self);

    fn send_reaction(&self, channel: &Channel, message: &Message, emoji: String, remove: bool);

    fn send_delete(&self, channel: &Channel, target_sent_timestamp: u64);

    fn send_delete_for_me(&self, channel: &Channel, message: &Message);

    async fn profile_name(&self, id: Uuid) -> Option<String>;

    /// Resolves contact name from user's profile via Signal server
    fn resolve_profile_name(
        &self,
        id: Uuid,
        profile_key: ProfileKeyBytes,
    ) -> oneshot::Receiver<Option<String>>;

    async fn contact(&self, id: Uuid) -> Option<Contact>;

    async fn receive_messages(
        &mut self,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = Box<Content>>>>>;

    async fn contacts(&self) -> Box<dyn Iterator<Item = Contact>>;
    async fn groups(&self) -> Box<dyn Iterator<Item = (GroupMasterKeyBytes, Group)>>;
}

pub struct ResolvedGroup {
    pub name: String,
    pub group_data: GroupData,
    pub profile_keys: Vec<ProfileKeyBytes>,
}

/// The installed sticker packs
#[derive(Debug, Default)]
pub struct InstalledStickers {
    /// Ids of all packs
    pub ids: Vec<Vec<u8>>,
    /// One of the packs that were not known, `None` if there are no more
    pub new_pack: Option<StickerPack>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StickerPack {
    pub id: Vec<u8>,
    pub title: String,
    pub stickers: Vec<Sticker>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sticker {
    pub pack_id: Vec<u8>,
    pub pack_key: Vec<u8>,
    /// Id within the pack
    pub id: u32,
    pub emoji: Option<String>,
    /// The image, as it is attached to a message with the sticker
    pub image: Attachment,
}

impl Sticker {
    /// Text of a message with a sticker
    pub(crate) fn text(emoji: Option<&str>) -> String {
        let emoji = emoji.filter(|emoji| !emoji.is_empty());
        format!("<{}>", emoji.unwrap_or("sticker"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: String,
    pub content_type: String,
    pub filename: PathBuf,
    pub size: u32,
}

impl Attachment {
    /// Parameter of the content type which marks the image of a sticker
    ///
    /// It is stored with the attachment, without a change of the database.
    const STICKER_PARAM: &str = "; sticker=1";

    /// Marks the image as a sticker, see [`Self::is_sticker`]
    pub(crate) fn sticker_pointer(mut pointer: AttachmentPointer) -> AttachmentPointer {
        pointer.content_type = Some(Self::sticker_content_type(pointer.content_type.as_deref()));
        pointer
    }

    pub(crate) fn sticker_content_type(content_type: Option<&str>) -> String {
        let content_type = content_type
            .and_then(|content_type| content_type.split(';').next())
            .filter(|content_type| content_type.starts_with("image/"))
            .unwrap_or("image/webp");
        format!("{content_type}{}", Self::STICKER_PARAM)
    }

    /// Whether this is the image of a sticker, and not a file that was attached
    pub fn is_sticker(&self) -> bool {
        self.content_type.ends_with(Self::STICKER_PARAM)
    }
}
