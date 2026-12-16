//! System tray icon and its menu.

/// What the user asked for through the tray.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    Settings,
    PauseAll,
    ResumeAll,
    Quit,
}

pub use imp::Tray;

#[cfg(windows)]
mod imp {
    use super::TrayCommand;
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub struct Tray {
        _icon: TrayIcon,
        show: MenuId,
        settings: MenuId,
        pause: MenuId,
        resume: MenuId,
        quit: MenuId,
    }

    fn load_icon() -> Option<Icon> {
        let img = image::load_from_memory(include_bytes!("../assets/tray.png")).ok()?.into_rgba8();
        let (w, h) = img.dimensions();
        Icon::from_rgba(img.into_raw(), w, h).ok()
    }

    impl Tray {
        pub fn create() -> Option<Tray> {
            let show = MenuItem::new("Show transfers", true, None);
            let settings = MenuItem::new("Settings", true, None);
            let pause = MenuItem::new("Pause all", true, None);
            let resume = MenuItem::new("Resume all", true, None);
            let quit = MenuItem::new("Quit Rustopy", true, None);
            let menu = Menu::new();
            menu.append_items(&[
                &show,
                &settings,
                &PredefinedMenuItem::separator(),
                &pause,
                &resume,
                &PredefinedMenuItem::separator(),
                &quit,
            ])
            .ok()?;

            let mut builder = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("Rustopy");
            if let Some(icon) = load_icon() {
                builder = builder.with_icon(icon);
            }
            let icon = match builder.build() {
                Ok(i) => i,
                Err(e) => {
                    tracing::error!(error = %e, "could not create the tray icon");
                    return None;
                }
            };
            Some(Tray {
                _icon: icon,
                show: show.id().clone(),
                settings: settings.id().clone(),
                pause: pause.id().clone(),
                resume: resume.id().clone(),
                quit: quit.id().clone(),
            })
        }

        /// Drains pending tray and menu events.
        pub fn poll(&self) -> Vec<TrayCommand> {
            let mut out = Vec::new();
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                let cmd = if ev.id == self.show {
                    TrayCommand::Show
                } else if ev.id == self.settings {
                    TrayCommand::Settings
                } else if ev.id == self.pause {
                    TrayCommand::PauseAll
                } else if ev.id == self.resume {
                    TrayCommand::ResumeAll
                } else if ev.id == self.quit {
                    TrayCommand::Quit
                } else {
                    continue;
                };
                out.push(cmd);
            }
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                match ev {
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                    | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => out.push(TrayCommand::Show),
                    _ => {}
                }
            }
            out
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::TrayCommand;

    pub struct Tray;

    impl Tray {
        pub fn create() -> Option<Tray> {
            None
        }

        pub fn poll(&self) -> Vec<TrayCommand> {
            Vec::new()
        }
    }
}
