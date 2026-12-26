// SPDX-License-Identifier: GPL-3.0-only

use crate::power;
use crate::power::PowerAction;
use cosmic::app::{Core, Task};
use cosmic::applet::{menu_button, padded_control};
use cosmic::cosmic_config::{Config, CosmicConfigEntry};
use cosmic::cosmic_theme::Spacing;
use cosmic::cosmic_theme::palette::WithAlpha;
use cosmic::iced::keyboard::{self, Key};
use cosmic::iced::window::{self, Id};
use cosmic::iced::{Alignment, Length, Limits, Subscription};
use cosmic::iced::{Event, event::Status};
use cosmic::theme;
use cosmic::widget;
use cosmic::{Application, Element};
use liblog::{IMAGES, LogoMenuConfig, MenuItem, MenuItemType};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const ID: &str = "dev.cappsy.CosmicExtAppletLogoMenu";

pub struct LogoMenu {
    core: Core,
    popup: Option<Id>,
    config: LogoMenuConfig,
    is_flatpak: bool,
    osd_cmd: String,
    in_panel: bool,
    main_focused: bool,
    pending_focus_check: Option<Id>,
}

#[derive(Debug, Clone)]
pub enum Message {
    TogglePopup,
    PopupClosed(Id),
    Run(String),
    Action(power::PowerAction),
    MenuKey(Id, char),
    WindowFocusChanged(Id, bool),
    PopupFocused,
    PopupUnfocused(Id),
    CheckPopupFocus,
    Zbus(Result<(), zbus::Error>),
    ConfigUpdate(LogoMenuConfig),
}

impl Application for LogoMenu {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;
    const APP_ID: &str = ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: Self::Flags) -> (Self, Task<Self::Message>) {
        // Load config
        let helper = Config::new(ID, LogoMenuConfig::VERSION).ok();
        let config: LogoMenuConfig = helper
            .as_ref()
            .map(|helper| {
                LogoMenuConfig::get_entry(helper).unwrap_or_else(|(_errors, config)| config)
            })
            .unwrap_or_default();

        // set flatpag flag
        let is_flatpak = is_flatpak();

        // get cosmic_osd command based on the distro
        let osd_cmd = match is_nixos() {
            true => String::from("/run/current-system/sw/bin/cosmic-osd"),
            false => String::from("cosmic-osd"),
        };

        let app = LogoMenu {
            core,
            popup: None,
            config,
            is_flatpak,
            osd_cmd,
            in_panel: is_panel(),
            main_focused: false,
            pending_focus_check: None,
        };
        (app, Task::none())
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn view(&self) -> Element<'_, Self::Message> {
        // If custom logo is active and there is a valid one set
        let logo_widget = if self.config.custom_logo_active
            && Path::new(&self.config.custom_logo_path).exists()
        {
            // Load custom logo
            cosmic::widget::icon::from_svg_bytes(fs::read(&self.config.custom_logo_path).unwrap())
                .symbolic(self.config.custom_logo_path.contains("-symbolic.svg"))
        } else {
            // Get the current logo with appropriate fallback
            let selected_logo_name = if IMAGES.contains_key(&self.config.logo) {
                &self.config.logo
            } else {
                &LogoMenuConfig::default().logo
            };
            let logo_bytes = IMAGES[selected_logo_name];

            cosmic::widget::icon::from_svg_bytes(logo_bytes.0).symbolic(logo_bytes.1)
        };

        // Size the logo as a non-symbolic icon regardless of its type so every logo gets the same footprint
        let symbolic = logo_widget.symbolic;
        let suggested = self.core.applet.suggested_size(false);
        let logo = widget::icon(logo_widget)
            .class(if symbolic {
                cosmic::theme::Svg::Custom(std::rc::Rc::new(|theme| {
                    cosmic::iced::widget::svg::Style {
                        color: Some(theme.cosmic().background(theme.transparent).on.into()),
                    }
                }))
            } else {
                cosmic::theme::Svg::default()
            })
            .width(cosmic::iced::Length::Fixed(suggested.0 as f32))
            .height(cosmic::iced::Length::Fixed(suggested.1 as f32));

        self.core
            .applet
            .button_from_element(logo, false)
            .on_press(Message::TogglePopup)
            .padding(0)
            .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Self::Message> {
        let Spacing {
            space_xxs, space_s, ..
        } = cosmic::theme::active().cosmic().spacing;

        // Get the menu from config
        let config_menuitems = &self.config.menu_items;

        let mut content_list = widget::column([]).padding([8, 0]).spacing(0);
        for item in &config_menuitems.items {
            match activation_message(item) {
                Some(message) => {
                    content_list = content_list.push(
                        menu_button(menu_item_label(
                            item.label().unwrap_or_default(),
                            item.keybind(),
                        ))
                        .on_press(message),
                    )
                }
                None => {
                    content_list = content_list.push(
                        padded_control(widget::divider::horizontal::default())
                            .padding([space_xxs, space_s]),
                    )
                }
            };
        }

        self.core.applet.popup_container(content_list).into()
    }

    fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            self.core
                .watch_config(ID)
                .map(|res| Message::ConfigUpdate(res.config)),
            cosmic::iced::event::listen_with(applet_event),
        ];

        if self.pending_focus_check.is_some() {
            subscriptions.push(
                cosmic::iced::time::every(Duration::from_millis(10))
                    .map(|_| Message::CheckPopupFocus),
            );
        }

        Subscription::batch(subscriptions)
    }

    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        match message {
            Message::TogglePopup => {
                return if let Some(p) = self.popup.take() {
                    cosmic::surface::surface_task(cosmic::surface::action::destroy_popup(p))
                } else {
                    cosmic::surface::surface_task(cosmic::surface::action::app_popup(
                        |_| Default::default(),
                        |app: &mut LogoMenu| {
                            let new_id = Id::unique();
                            app.popup.replace(new_id);
                            let mut popup_settings = app.core.applet.get_popup_settings(
                                app.core.main_window_id().unwrap(),
                                new_id,
                                None,
                                None,
                                None,
                            );
                            popup_settings.positioner.size_limits = Limits::NONE
                                .max_width(372.0)
                                .min_width(300.0)
                                .min_height(200.0)
                                .max_height(1080.0);
                            if app.in_panel {
                                // cosmic-panel clears keyboard focus from applet popups when
                                // the popup grabs input. Without a grab, cosmic-panel keeps
                                // the popup focused, so keybind events reach it immediately.
                                popup_settings.grab = false;
                            }
                            popup_settings
                        },
                        None,
                    ))
                };
            }
            Message::Action(action) => {
                let osd_arg = match action {
                    power::PowerAction::LogOut => "log-out",
                    power::PowerAction::Restart => "restart",
                    power::PowerAction::Shutdown => "shutdown",
                    _ => return action.perform(),
                };

                if self.is_flatpak {
                    if let Err(_err) = Command::new("flatpak-spawn")
                        .arg("--host")
                        .arg(&self.osd_cmd)
                        .arg(osd_arg)
                        .spawn()
                    {
                        return action.perform();
                    }
                } else if let Err(_err) = Command::new("cosmic-osd").arg(osd_arg).spawn() {
                    return action.perform();
                }

                return close_popup(self.popup);
            }
            Message::Zbus(result) => {
                if let Err(e) = result {
                    eprintln!("cosmic-ext-applet-logomenu ERROR: '{}'", e);
                }
            }
            Message::MenuKey(window, key) => {
                if self.popup != Some(window) {
                    return Task::none();
                }

                let activation = self
                    .config
                    .menu_items
                    .items
                    .iter()
                    .find(|item| item.keybind().is_some_and(|k| k.eq_ignore_ascii_case(&key)))
                    .and_then(activation_message);

                if let Some(message) = activation {
                    return self.update(message);
                }
            }
            Message::WindowFocusChanged(window, focused) => {
                if self.core.main_window_id() == Some(window) {
                    self.main_focused = focused;
                }
            }
            Message::PopupFocused => {
                self.main_focused = false;
                self.pending_focus_check = None;
            }
            Message::PopupUnfocused(window) => {
                if self.in_panel && self.popup == Some(window) {
                    // Wait briefly so focus events delivered alongside the popup unfocus
                    // can be processed before deciding whether to close the popup.
                    self.pending_focus_check = Some(window);
                }
            }
            Message::CheckPopupFocus => {
                if let Some(window) = self.pending_focus_check.take()
                    && self.in_panel
                    && self.popup == Some(window)
                    && !self.main_focused
                {
                    return close_popup(self.popup.take());
                }
            }
            Message::PopupClosed(id) => {
                if self.popup.as_ref() == Some(&id) {
                    self.popup = None;
                }
            }
            Message::Run(action) => {
                if self.is_flatpak
                    && action != "cosmic-ext-logomenu-settings"
                    && action != "cosmic-logomenu-settings"
                {
                    match Command::new("flatpak-spawn")
                        .args(["--host", "/bin/sh", "-c", "-l", &action])
                        .spawn()
                    {
                        Ok(_) => {}
                        Err(e) => eprintln!("Error executing command: {}", e),
                    }
                } else {
                    match Command::new("bash")
                        .arg("-c")
                        .arg(if &action == "cosmic-logomenu-settings" {
                            "cosmic-ext-logomenu-settings"
                        } else {
                            &action
                        })
                        .spawn()
                    {
                        Ok(_) => {}
                        Err(e) => eprintln!("Error executing command: {}", e),
                    };
                }

                return close_popup(self.popup);
            }
            Message::ConfigUpdate(config) => {
                self.config = config;
            }
        }
        Task::none()
    }

    fn style(&self) -> std::option::Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

fn activation_message(item: &MenuItem) -> Option<Message> {
    match item.item_type() {
        MenuItemType::LaunchAction => Some(Message::Run(item.command().unwrap_or_default())),
        MenuItemType::PowerAction => Some(Message::Action(match item.command() {
            Some(command) => match command.as_ref() {
                "Lock" => PowerAction::Lock,
                "Logout" => PowerAction::LogOut,
                "Suspend" => PowerAction::Suspend,
                "Restart" => PowerAction::Restart,
                "Shutdown" => PowerAction::Shutdown,
                _ => PowerAction::LogOut,
            },
            _ => PowerAction::Shutdown,
        })),
        MenuItemType::Divider => None,
    }
}

fn applet_event(event: Event, status: Status, window: Id) -> Option<Message> {
    match event {
        Event::Window(window::Event::Focused) => Some(Message::WindowFocusChanged(window, true)),
        Event::Window(window::Event::Unfocused) => Some(Message::WindowFocusChanged(window, false)),
        Event::PlatformSpecific(cosmic::iced::event::PlatformSpecific::Wayland(
            cosmic::iced::event::wayland::Event::Popup(
                cosmic::iced::event::wayland::PopupEvent::Focused,
                _,
                _,
            ),
        )) => Some(Message::PopupFocused),
        Event::PlatformSpecific(cosmic::iced::event::PlatformSpecific::Wayland(
            cosmic::iced::event::wayland::Event::Popup(
                cosmic::iced::event::wayland::PopupEvent::Unfocused,
                _,
                _,
            ),
        )) => Some(Message::PopupUnfocused(window)),
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: Key::Character(text),
            modifiers,
            ..
        }) if status == Status::Ignored
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo() =>
        {
            text.chars().next().map(|c| Message::MenuKey(window, c))
        }
        _ => None,
    }
}

fn menu_item_label<'a>(label: String, keybind: Option<char>) -> Element<'a, Message> {
    let mut row = widget::row::with_capacity(2)
        .push(widget::text::body(label).width(Length::Fill))
        .align_y(Alignment::Center);

    if let Some(keybind) = keybind {
        row = row.push(
            widget::text::body(keybind.to_uppercase().to_string()).class(theme::Text::Color(
                theme::active()
                    .cosmic()
                    .on_bg_component_color()
                    .with_alpha(0.75)
                    .into(),
            )),
        );
    }

    row.into()
}

fn close_popup(mut popup: Option<Id>) -> Task<Message> {
    if let Some(p) = popup.take() {
        cosmic::surface::surface_task(cosmic::surface::action::destroy_popup(p))
    } else {
        Task::none()
    }
}

#[cfg(feature = "flatpak")]
fn is_flatpak() -> bool {
    true
}

#[cfg(not(feature = "flatpak"))]
fn is_flatpak() -> bool {
    false
}

fn is_nixos() -> bool {
    fs::exists("/run/host/etc/NIXOS").unwrap_or(false)
}

fn is_panel() -> bool {
    std::env::var_os("COSMIC_PANEL_NAME").is_some()
}
