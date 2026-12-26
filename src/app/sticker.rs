//! Sending of stickers

use anyhow::anyhow;
use crokey::Combiner;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tracing::error;

use crate::command::{Command, WindowMode};
use crate::event::Event;
use crate::signal::InstalledStickers;
use crate::stickers::Move;

use super::{App, MessageId};

impl App {
    pub(super) fn toggle_sticker_picker(&mut self) {
        if self.stickers.is_shown {
            self.stickers.close();
        } else if self.selected_channel_id().is_some() {
            self.stickers.open();
            self.load_sticker_packs();
            if !self.stickers.is_requested {
                self.stickers.is_requested = true;
                self.signal_manager.request_sticker_packs();
            }
        }
    }

    /// Looks for packs that were installed while the picker is shown
    pub fn step_stickers(&mut self) {
        if self.stickers.is_shown {
            self.load_sticker_packs();
        }
    }

    fn load_sticker_packs(&mut self) {
        if self.stickers.is_loading {
            return;
        }
        self.stickers.is_loading = true;
        let response = self
            .signal_manager
            .load_sticker_pack(self.stickers.pack_ids());
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let result = response
                .await
                .unwrap_or_else(|_| Err(anyhow!("response for loading stickers was lost")));
            let _ = tx.send(Event::StickerPackLoaded(result));
        });
    }

    pub(super) fn on_sticker_pack_loaded(&mut self, result: anyhow::Result<InstalledStickers>) {
        self.stickers.is_loading = false;
        match result {
            Ok(installed) => {
                let is_new = installed.new_pack.is_some();
                self.stickers.update(installed);
                if is_new {
                    // there can be more
                    self.load_sticker_packs();
                }
            }
            Err(error) => error!(%error, "failed to load stickers"),
        }
    }

    /// Commands that can be used in the sticker picker
    pub(super) fn sticker_picker_command(&self, key: &KeyEvent) -> Option<Command> {
        let keys = Combiner::default().transform(*key)?;
        let command = |mode: WindowMode| self.mode_keybindings.get(&mode)?.get(&keys).cloned();
        command(WindowMode::Anywhere).or_else(|| {
            command(WindowMode::Normal).filter(|command| *command == Command::ToggleStickers)
        })
    }

    pub(super) fn on_sticker_picker_key(&mut self, key: KeyEvent) {
        let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let is_alt = key.modifiers.contains(KeyModifiers::ALT);
        let direction = match key.code {
            KeyCode::Left | KeyCode::BackTab => Move::Left,
            KeyCode::Right | KeyCode::Tab => Move::Right,
            KeyCode::Up => Move::Up,
            KeyCode::Down => Move::Down,
            KeyCode::Char('k') if is_ctrl => Move::Up,
            KeyCode::Char('j') if is_ctrl => Move::Down,
            KeyCode::PageUp => Move::PageUp,
            KeyCode::PageDown => Move::PageDown,
            KeyCode::Enter => return self.send_selected_sticker(),
            KeyCode::Esc => return self.stickers.close(),
            code => {
                let input = &mut self.stickers.input;
                match code {
                    KeyCode::Backspace => input.on_backspace(),
                    KeyCode::Char('w') if is_ctrl => input.on_delete_word(),
                    KeyCode::Char('u') if is_ctrl => input.on_delete_line(),
                    KeyCode::Char(c) if !is_ctrl && !is_alt => input.put_char(c),
                    _ => return,
                }
                return self.stickers.on_input();
            }
        };
        self.stickers.select(direction);
    }

    /// Sends the selected sticker, as a reply if a message is selected
    fn send_selected_sticker(&mut self) {
        let Some(sticker) = self.stickers.selected().cloned() else {
            return;
        };
        let Some(channel) = self.selected_channel() else {
            return;
        };
        let channel_id = channel.id;
        let quote = self.selected_message();
        let (message, response) = self.signal_manager.send_sticker(
            channel,
            self.next_timestamp(channel_id),
            &sticker,
            quote.as_deref(),
        );

        self.await_sent_result(MessageId::new(channel_id, message.arrived_at), response);
        self.store_message(channel_id, message);
        self.stickers.close();
        self.reset_message_selection();
        self.reset_unread_messages();
        self.bubble_up_channel(channel_id);
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use crate::app::tests::test_app_with;
    use crate::signal::test::SignalManagerMock;
    use crate::stickers::tests::pack;

    use super::*;

    async fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
        app.on_key(KeyEvent::new(code, modifiers)).await.unwrap();
    }

    async fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c), KeyModifiers::NONE).await;
        }
    }

    /// Handles events until all packs are loaded
    async fn load_packs(app: &mut App, events: &mut mpsc::UnboundedReceiver<Event>) {
        while app.stickers.is_loading {
            let event = events.recv().await.unwrap();
            app.handle_event(event).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_send_sticker() {
        let signal_manager = SignalManagerMock::new();
        let packs = signal_manager.sticker_packs.clone();
        *packs.borrow_mut() = vec![pack("Cats", &["👋", "😀"]), pack("Dogs", &["😀", "🎉"])];
        let (mut app, mut events, sent_messages) = test_app_with(signal_manager).await;
        type_text(&mut app, "draft").await;

        press(&mut app, KeyCode::Char('s'), KeyModifiers::ALT).await;
        assert!(app.stickers.is_shown);
        assert!(!app.stickers.is_loaded);
        load_packs(&mut app, &mut events).await;
        assert_eq!(app.stickers.matches().count(), 4);

        // the text is searched, and the draft stays as it is
        type_text(&mut app, "grinning").await;
        assert_eq!(app.stickers.matches().count(), 2);
        press(&mut app, KeyCode::Right, KeyModifiers::NONE).await;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
        assert!(!app.stickers.is_shown);
        assert_eq!(app.input.data, "draft");

        let sent = sent_messages.borrow()[0].clone();
        assert_eq!(sent.message.as_deref(), Some("<😀>"));
        assert_eq!(sent.attachments.len(), 1);
        assert_eq!(sent.attachments[0].id, "Dogs-0");
        assert!(sent.attachments[0].is_sticker());
        assert!(sent.quote.is_none());
        let channel_id = app.selected_channel_id().unwrap();
        let message_id = MessageId::new(channel_id, sent.arrived_at);
        let stored = app.storage.message(message_id).unwrap();
        assert_eq!(stored.attachments, sent.attachments);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_reply_with_sticker() {
        let signal_manager = SignalManagerMock::new();
        *signal_manager.sticker_packs.borrow_mut() = vec![pack("Cats", &["👋"])];
        let (mut app, mut events, sent_messages) = test_app_with(signal_manager).await;

        press(&mut app, KeyCode::PageUp, KeyModifiers::NONE).await;
        press(&mut app, KeyCode::Char('s'), KeyModifiers::ALT).await;
        load_packs(&mut app, &mut events).await;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;

        let sent = sent_messages.borrow()[0].clone();
        let quote = sent.quote.unwrap();
        assert_eq!(quote.message.as_deref(), Some("First message"));
        assert!(app.selected_message().is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_sticker_picker_without_stickers() {
        let signal_manager = SignalManagerMock::new();
        let packs = signal_manager.sticker_packs.clone();
        let (mut app, mut events, sent_messages) = test_app_with(signal_manager).await;

        press(&mut app, KeyCode::Char('s'), KeyModifiers::ALT).await;
        load_packs(&mut app, &mut events).await;
        assert!(app.stickers.is_loaded);
        assert!(!app.stickers.has_packs());
        // there is nothing to send
        press(&mut app, KeyCode::Down, KeyModifiers::NONE).await;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE).await;
        assert!(sent_messages.borrow().is_empty());

        // a pack is installed while the picker is shown
        packs.borrow_mut().push(pack("Cats", &["👋"]));
        app.step_stickers();
        load_packs(&mut app, &mut events).await;
        assert_eq!(app.stickers.matches().count(), 1);

        for code in [KeyCode::Esc, KeyCode::Char('s')] {
            app.stickers.open();
            press(&mut app, code, KeyModifiers::ALT).await;
            assert!(!app.stickers.is_shown, "{code:?}");
        }
        assert!(sent_messages.borrow().is_empty());
    }
}
