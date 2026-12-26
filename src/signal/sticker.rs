//! Installed sticker packs, and sending of their stickers

use std::path::Path;

use anyhow::{Context, anyhow};
use presage::libsignal_service::protocol::ServiceId;
use presage::libsignal_service::sender::AttachmentSpec;
use presage::manager::Registered;
use presage::proto::{DataMessage, data_message};
use presage::store::ContentsStore;
use presage_store_sqlite::SqliteStore;
use tracing::error;

use crate::data::ChannelId;

use super::{Attachment, InstalledStickers, Sticker, StickerPack};

/// Loads the first installed pack that is not `known`
///
/// The images of its stickers are saved as files, since this is what can be drawn. A pack or a
/// sticker which cannot be loaded is only logged, so that it does not block the others.
pub(super) async fn load_pack(
    store: &SqliteStore,
    data_dir: &Path,
    known: &[Vec<u8>],
) -> anyhow::Result<InstalledStickers> {
    let ids = store.sticker_pack_ids().await?;
    let new_pack = match ids.iter().find(|id| !known.contains(id)) {
        Some(id) => match store.sticker_pack(id).await {
            Ok(pack) => pack.map(|pack| save_pack(data_dir, pack)),
            Err(error) => {
                error!(%error, "failed to load sticker pack");
                Some(StickerPack {
                    id: id.clone(),
                    title: String::new(),
                    stickers: Vec::new(),
                })
            }
        },
        None => None,
    };
    Ok(InstalledStickers { ids, new_pack })
}

fn save_pack(data_dir: &Path, pack: presage::store::StickerPack) -> StickerPack {
    let dir = data_dir
        .join("files")
        .join("stickers")
        .join(hex::encode(&pack.id));
    let stickers = pack.manifest.stickers.into_iter().filter_map(|sticker| {
        let image = save_image(&dir, &sticker)
            .inspect_err(|error| error!(id = sticker.id, %error, "failed to save sticker"))
            .ok()?;
        Some(Sticker {
            pack_id: pack.id.clone(),
            pack_key: pack.key.clone(),
            id: sticker.id,
            emoji: sticker.emoji,
            image,
        })
    });
    StickerPack {
        stickers: stickers.collect(),
        title: pack.manifest.title,
        id: pack.id,
    }
}

fn save_image(dir: &Path, sticker: &presage::store::Sticker) -> anyhow::Result<Attachment> {
    let bytes = sticker.bytes.as_deref().context("sticker has no image")?;
    let format = image::guess_format(bytes).ok();
    let extension = format.and_then(|format| format.extensions_str().first().copied());
    let filename = dir.join(format!("{}.{}", sticker.id, extension.unwrap_or("webp")));

    // the size differs if writing the file was interrupted
    let size = std::fs::metadata(&filename).map(|metadata| metadata.len());
    if size.ok() != Some(bytes.len() as u64) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("failed to create dir: {}", dir.display()))?;
        std::fs::write(&filename, bytes)
            .with_context(|| format!("failed to write: {}", filename.display()))?;
    }

    let content_type = sticker.content_type.as_deref().filter(|ty| !ty.is_empty());
    let content_type = content_type.or(format.map(|format| format.to_mime_type()));
    Ok(Attachment {
        id: format!("sticker-{}", sticker.id),
        content_type: Attachment::sticker_content_type(content_type),
        filename,
        size: bytes.len() as u32,
    })
}

/// Uploads the image of the sticker, and sends `data_message` with the sticker
pub(super) async fn send(
    mut manager: presage::Manager<SqliteStore, Registered>,
    channel_id: ChannelId,
    sticker: Sticker,
    mut data_message: DataMessage,
    timestamp: u64,
) -> anyhow::Result<()> {
    let bytes = std::fs::read(&sticker.image.filename).context("failed to read the sticker")?;
    let spec = attachment_spec(&sticker.image, &bytes);
    let pointer = manager
        .upload_attachment(spec, bytes)
        .await?
        .map_err(|error| anyhow!("failed to upload the sticker: {error}"))?;
    data_message.sticker = Some(data_message::Sticker {
        pack_id: Some(sticker.pack_id),
        pack_key: Some(sticker.pack_key),
        sticker_id: Some(sticker.id),
        data: Some(pointer),
        emoji: sticker.emoji,
    });

    match channel_id {
        ChannelId::User(uuid) => {
            manager
                .send_message(ServiceId::Aci(uuid.into()), data_message, timestamp)
                .await?;
        }
        ChannelId::Group(_) => {
            let master_key = data_message
                .group_v2
                .as_ref()
                .and_then(|group| group.master_key.clone())
                .context("cannot send to a channel without group data")?;
            manager
                .send_message_to_group(&master_key, data_message, timestamp)
                .await?;
        }
    }
    Ok(())
}

fn attachment_spec(image: &Attachment, bytes: &[u8]) -> AttachmentSpec {
    let dimensions = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok());
    // without the parameter that marks stickers in gurk
    let content_type = image.content_type.split(';').next().unwrap_or_default();
    AttachmentSpec {
        content_type: content_type.to_string(),
        length: bytes.len(),
        width: dimensions.map(|(width, _)| width),
        height: dimensions.map(|(_, height)| height),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgba, RgbaImage};
    use presage::model::identity::OnNewIdentity;
    use presage::store::StickerPackManifest;

    use super::*;

    fn png(size: u32) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(size, size, Rgba([0, 200, 0, 255]))
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn presage_pack(id: u8, images: Vec<Option<Vec<u8>>>) -> presage::store::StickerPack {
        let stickers =
            images
                .into_iter()
                .zip(0..)
                .map(|(bytes, sticker_id)| presage::store::Sticker {
                    id: sticker_id,
                    emoji: Some("👋".to_string()),
                    content_type: None,
                    bytes,
                });
        presage::store::StickerPack {
            id: vec![id; 16],
            key: vec![id; 32],
            manifest: StickerPackManifest {
                title: format!("Pack {id}"),
                author: String::new(),
                cover: None,
                stickers: stickers.collect(),
            },
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_load_packs() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = SqliteStore::open("sqlite::memory:", OnNewIdentity::Trust)
            .await
            .unwrap();
        let load = async |store: &SqliteStore, known: &[Vec<u8>]| {
            load_pack(store, dir.path(), known).await.unwrap()
        };
        assert!(load(&store, &[]).await.ids.is_empty());

        // the second sticker has no image
        let pack = presage_pack(1, vec![Some(png(8)), None, Some(png(16))]);
        store.add_sticker_pack(&pack).await.unwrap();
        store
            .add_sticker_pack(&presage_pack(2, vec![]))
            .await
            .unwrap();

        // one pack at a time, until all are known
        let mut known = Vec::new();
        let mut packs = Vec::new();
        while let Some(pack) = load(&store, &known).await.new_pack {
            known.push(pack.id.clone());
            packs.push(pack);
        }
        assert_eq!(packs.len(), 2);
        let pack = packs.iter().find(|pack| pack.title == "Pack 1").unwrap();
        assert_eq!(pack.stickers.len(), 2);
        let sticker = &pack.stickers[1];
        assert_eq!((sticker.id, sticker.pack_key.as_slice()), (2, &[1; 32][..]));
        assert_eq!(sticker.image.content_type, "image/png; sticker=1");
        assert_eq!(std::fs::read(&sticker.image.filename).unwrap(), png(16));

        // an incomplete file is written again
        std::fs::write(&sticker.image.filename, b"incomplete").unwrap();
        load(&store, &[vec![2; 16]]).await;
        assert_eq!(std::fs::read(&sticker.image.filename).unwrap(), png(16));

        store.remove_sticker_pack(&[1; 16]).await.unwrap();
        assert_eq!(load(&store, &known).await.ids, [vec![2; 16]]);
    }

    #[test]
    fn test_attachment_spec() {
        let bytes = png(16);
        let image = Attachment {
            id: "sticker-0".to_string(),
            content_type: "image/png; sticker=1".to_string(),
            filename: "0.png".into(),
            size: bytes.len() as u32,
        };
        let spec = attachment_spec(&image, &bytes);
        assert_eq!(spec.content_type, "image/png");
        assert_eq!((spec.width, spec.height), (Some(16), Some(16)));
        assert_eq!(spec.length, bytes.len());
    }
}
