//! Picker for sending a sticker of the installed sticker packs

use emojis::SkinTone;
use unicode_segmentation::UnicodeSegmentation;

use crate::input::Input;
use crate::signal::{InstalledStickers, Sticker, StickerPack};

#[derive(Default)]
pub(crate) struct StickerPicker {
    pub is_shown: bool,
    /// Whether the packs were requested from the primary device since gurk was started
    pub is_requested: bool,
    pub is_loading: bool,
    /// Whether it is known if there are installed packs
    pub is_loaded: bool,
    /// Text to search for
    pub input: Input,
    /// Sorted by title
    packs: Vec<StickerPack>,
    /// Position of the selected sticker among the matching ones
    selected: usize,
    /// Size of the grid when it was drawn last
    columns: usize,
    rows: usize,
    first_row: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Move {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
}

impl StickerPicker {
    pub fn open(&mut self) {
        self.input.take();
        self.selected = 0;
        self.first_row = 0;
        self.is_shown = true;
    }

    pub fn close(&mut self) {
        self.is_shown = false;
    }

    pub fn has_packs(&self) -> bool {
        !self.packs.is_empty()
    }

    pub fn pack_ids(&self) -> Vec<Vec<u8>> {
        self.packs.iter().map(|pack| pack.id.clone()).collect()
    }

    /// Adds the new pack, and drops the packs that are not installed anymore
    pub fn update(&mut self, installed: InstalledStickers) {
        self.is_loaded = true;
        let selected = self.selected().cloned();
        self.packs.retain(|pack| installed.ids.contains(&pack.id));
        self.packs.extend(installed.new_pack);
        self.packs
            .sort_by_cached_key(|pack| (pack.title.to_lowercase(), pack.id.clone()));
        // the selection stays at the same sticker
        self.selected = selected
            .and_then(|selected| self.matches().position(|(_, sticker)| *sticker == selected))
            .unwrap_or(0);
    }

    /// The stickers matching the search text, with their pack
    pub fn matches(&self) -> impl Iterator<Item = (&StickerPack, &Sticker)> {
        let text = self.input.data.trim().trim_matches(':').to_lowercase();
        self.packs.iter().flat_map(move |pack| {
            let is_title_matching = pack.title.to_lowercase().contains(&text);
            let text = text.clone();
            pack.stickers
                .iter()
                .filter(move |sticker| is_title_matching || is_emoji_matching(sticker, &text))
                .map(move |sticker| (pack, sticker))
        })
    }

    pub fn selected(&self) -> Option<&Sticker> {
        let (_, sticker) = self.matches().nth(self.selected)?;
        Some(sticker)
    }

    /// Called when the search text was changed
    pub fn on_input(&mut self) {
        self.selected = 0;
    }

    pub fn select(&mut self, direction: Move) {
        let Some(last) = self.matches().count().checked_sub(1) else {
            return;
        };
        let columns = self.columns.max(1);
        let page = columns * self.rows.max(1);
        let selected = self.selected;
        self.selected = match direction {
            Move::Left => selected.saturating_sub(1),
            Move::Right => selected + 1,
            // stay in the same column
            Move::Up => selected.checked_sub(columns).unwrap_or(selected),
            Move::Down if selected / columns < last / columns => selected + columns,
            Move::Down => selected,
            Move::PageUp => selected.saturating_sub(page),
            Move::PageDown => selected + page,
        }
        .min(last);
    }

    /// Scrolls to the selected sticker, and returns the range of the visible ones
    pub fn layout(&mut self, columns: usize, rows: usize) -> std::ops::Range<usize> {
        self.columns = columns.max(1);
        self.rows = rows.max(1);
        let count = self.matches().count();
        self.selected = self.selected.min(count.saturating_sub(1));
        let row = self.selected / self.columns;
        self.first_row = self
            .first_row
            .clamp((row + 1).saturating_sub(self.rows), row);
        let start = self.first_row * self.columns;
        start..(start + self.columns * self.rows).min(count)
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }
}

fn is_emoji_matching(sticker: &Sticker, text: &str) -> bool {
    let Some(emoji) = sticker.emoji.as_deref() else {
        return false;
    };
    // there can be several emojis
    emoji.contains(text)
        || emoji.graphemes(true).filter_map(emojis::get).any(|emoji| {
            // only the emoji without a skin tone has shortcodes
            let emoji = emoji.with_skin_tone(SkinTone::Default).unwrap_or(emoji);
            emoji.name().contains(text) || emoji.shortcodes().any(|code| code.contains(text))
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::signal::Attachment;

    use super::*;

    pub(crate) fn pack(title: &str, emojis: &[&str]) -> StickerPack {
        let id = title.as_bytes().to_vec();
        let stickers = emojis.iter().zip(0..).map(|(emoji, sticker_id)| Sticker {
            pack_id: id.clone(),
            pack_key: vec![0; 32],
            id: sticker_id,
            emoji: Some(emoji.to_string()),
            image: Attachment {
                id: format!("{title}-{sticker_id}"),
                content_type: "image/webp; sticker=1".to_string(),
                filename: format!("/does/not/exist/{title}/{sticker_id}.webp").into(),
                size: 42,
            },
        });
        StickerPack {
            title: title.to_string(),
            stickers: stickers.collect(),
            id,
        }
    }

    fn picker(packs: Vec<StickerPack>) -> StickerPicker {
        let mut picker = StickerPicker::default();
        for pack in packs {
            let mut ids = picker.pack_ids();
            ids.push(pack.id.clone());
            picker.update(InstalledStickers {
                ids,
                new_pack: Some(pack),
            });
        }
        picker.open();
        picker
    }

    fn matches(picker: &mut StickerPicker, text: &str) -> Vec<String> {
        picker.input.data = text.to_string();
        picker.on_input();
        picker
            .matches()
            .map(|(_, sticker)| sticker.image.id.clone())
            .collect()
    }

    #[test]
    fn test_search() {
        let mut picker = picker(vec![
            pack("Dogs", &["😀", "👋🏽"]),
            pack("Bandit the Cat", &["👋", "❤️🎉"]),
        ]);
        // sorted by the title of the pack
        assert_eq!(
            matches(&mut picker, ""),
            ["Bandit the Cat-0", "Bandit the Cat-1", "Dogs-0", "Dogs-1"]
        );
        assert_eq!(
            matches(&mut picker, "cat"),
            ["Bandit the Cat-0", "Bandit the Cat-1"]
        );
        // name and shortcode of the emoji, also if there are several, or with a skin tone
        assert_eq!(
            matches(&mut picker, ":wave:"),
            ["Bandit the Cat-0", "Dogs-1"]
        );
        assert_eq!(matches(&mut picker, "party"), ["Bandit the Cat-1"]);
        assert_eq!(matches(&mut picker, "😀"), ["Dogs-0"]);
        assert!(matches(&mut picker, "nothing like this").is_empty());
        assert_eq!(picker.selected(), None);
    }

    #[test]
    fn test_select() {
        let mut picker = picker(vec![pack("Dogs", &["😀"; 8])]);
        // 0 1 2
        // 3 4 5
        // 6 7
        assert_eq!(picker.layout(3, 2), 0..6);
        for (direction, expected) in [
            (Move::Left, 0),
            (Move::Up, 0),
            (Move::Right, 1),
            (Move::Right, 2),
            (Move::Down, 5),
            // the last row is shorter
            (Move::Down, 7),
            (Move::Right, 7),
            (Move::Down, 7),
            (Move::Up, 4),
            (Move::PageUp, 0),
            (Move::PageDown, 6),
        ] {
            picker.select(direction);
            assert_eq!(picker.selected, expected, "{direction:?}");
        }
        // scrolled as far as needed
        assert_eq!(picker.layout(3, 2), 3..8);
        picker.select(Move::Up);
        assert_eq!(picker.layout(3, 2), 3..8);
        picker.select(Move::Up);
        assert_eq!(picker.layout(3, 2), 0..6);
    }

    #[test]
    fn test_update_keeps_selection() {
        let mut picker = picker(vec![pack("Dogs", &["😀", "👋"])]);
        picker.select(Move::Right);
        let new_pack = pack("Cats", &["😀"; 5]);
        picker.update(InstalledStickers {
            ids: vec![b"Dogs".to_vec(), b"Cats".to_vec()],
            new_pack: Some(new_pack),
        });
        assert_eq!(picker.selected().unwrap().image.id, "Dogs-1");

        // the pack was removed on another device
        picker.update(InstalledStickers {
            ids: vec![b"Cats".to_vec()],
            new_pack: None,
        });
        assert_eq!(picker.selected().unwrap().image.id, "Cats-0");
        assert_eq!(picker.pack_ids(), [b"Cats"]);
    }
}
