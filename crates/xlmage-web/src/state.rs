//! Global reactive application state (auth, CSRF, public settings, theme, toasts, command palette).

use leptos::prelude::*;
use leptos::task::spawn_local;
use thaw::Theme;
use xlmage_shared::{AuthMeResponse, PublicSettingsDto, SetupStatusResponse, UserRole};

use crate::api::{self, ApiError};
use crate::js;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthState {
    Loading,
    NeedsSetup(SetupStatusResponse),
    Unauthenticated,
    Authenticated(Box<AuthMeResponse>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

impl ThemeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn thaw_theme(self) -> Theme {
        let mut theme = match self {
            Self::Dark => Theme::dark(),
            Self::Light => Theme::light(),
        };
        let font_sans = "'Helvetica Neue', Inter, Arial, ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", Roboto, \"PingFang SC\", \"Hiragino Sans GB\", \"Microsoft YaHei\", \"Noto Sans CJK SC\", sans-serif";
        theme.common.set_font_family_base(font_sans.to_string());
        theme.common.set_font_family_numeric(font_sans.to_string());
        theme.common.set_font_weight_regular("400".to_string());
        theme.common.set_font_weight_semibold("700".to_string());
        theme.common.set_font_weight_bold("700".to_string());
        theme.common.set_border_radius_none("0".to_string());
        theme.common.set_border_radius_small("0".to_string());
        theme.common.set_border_radius_medium("0".to_string());
        theme.common.set_border_radius_large("0".to_string());
        theme.common.set_border_radius_x_large("0".to_string());
        theme.common.set_border_radius_circular("0".to_string());

        match self {
            Self::Light => {
                theme.color.set_color_neutral_background_1("#ffffff".to_string());
                theme.color.set_color_neutral_background_6("#d4d4d4".to_string());
                theme.color.set_color_neutral_foreground_1("#000000".to_string());
                theme.color.set_color_compound_brand_background("#000000".to_string());
                theme.color.set_color_compound_brand_background_hover("#ff0000".to_string());
                theme.color.set_color_compound_brand_background_pressed("#ff0000".to_string());
                theme.color.set_color_brand_stroke_1("#ff0000".to_string());
                theme.color.set_color_brand_stroke_2_contrast("#d4d4d4".to_string());
                theme.color.set_color_palette_red_background_3("#ff0000".to_string());
                theme.color.set_color_palette_green_background_3("#000000".to_string());
                theme.color.set_color_brand_foreground_link("#0057b8".to_string());
                theme.color.set_color_brand_foreground_link_hover("#ff0000".to_string());
            }
            Self::Dark => {
                theme.color.set_color_neutral_background_1("#000000".to_string());
                theme.color.set_color_neutral_background_6("#333333".to_string());
                theme.color.set_color_neutral_foreground_1("#ffffff".to_string());
                theme.color.set_color_compound_brand_background("#ffffff".to_string());
                theme.color.set_color_compound_brand_background_hover("#ff0000".to_string());
                theme.color.set_color_compound_brand_background_pressed("#ff0000".to_string());
                theme.color.set_color_brand_stroke_1("#ff0000".to_string());
                theme.color.set_color_brand_stroke_2_contrast("#333333".to_string());
                theme.color.set_color_palette_red_background_3("#ff0000".to_string());
                theme.color.set_color_palette_green_background_3("#ffffff".to_string());
                theme.color.set_color_brand_foreground_link("#66aaff".to_string());
                theme.color.set_color_brand_foreground_link_hover("#ff0000".to_string());
            }
        }
        theme
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Success,
    Error,
    Warning,
}

impl ToastKind {
    pub fn class(self) -> &'static str {
        match self {
            Self::Success => "toast toast-success",
            Self::Error => "toast toast-error",
            Self::Warning => "toast toast-warning",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastItem {
    pub id: u32,
    pub kind: ToastKind,
    pub message: String,
}

#[derive(Clone, Copy)]
pub struct AppState {
    pub auth: RwSignal<AuthState>,
    pub public_settings: RwSignal<Option<PublicSettingsDto>>,
    pub theme: RwSignal<ThemeMode>,
    pub thaw_theme: RwSignal<Theme>,
    pub toasts: RwSignal<Vec<ToastItem>>,
    pub next_toast_id: RwSignal<u32>,
    pub cmdk_open: RwSignal<bool>,
    pub mobile_nav_open: RwSignal<bool>,
    pub policy_mutates_bytes: RwSignal<Option<bool>>,
    pub worker_unavailable: RwSignal<bool>,
}

impl AppState {
    pub fn new() -> Self {
        let initial_theme = match js::ls_get("xlmage_theme_swiss").as_deref() {
            Some("dark") => ThemeMode::Dark,
            Some("light") => ThemeMode::Light,
            _ => ThemeMode::Light,
        };
        js::set_html_attr("data-theme", initial_theme.as_str());

        Self {
            auth: RwSignal::new(AuthState::Loading),
            public_settings: RwSignal::new(None),
            theme: RwSignal::new(initial_theme),
            thaw_theme: RwSignal::new(initial_theme.thaw_theme()),
            toasts: RwSignal::new(Vec::new()),
            next_toast_id: RwSignal::new(1),
            cmdk_open: RwSignal::new(false),
            mobile_nav_open: RwSignal::new(false),
            policy_mutates_bytes: RwSignal::new(None),
            worker_unavailable: RwSignal::new(false),
        }
    }

    pub fn toggle_theme(self) {
        let next = self.theme.get_untracked().toggle();
        js::set_theme_instant(next.as_str());
        self.theme.set(next);
        self.thaw_theme.set(next.thaw_theme());
        js::ls_set("xlmage_theme_swiss", next.as_str());
    }

    pub fn csrf_token(self) -> Option<String> {
        match self.auth.get_untracked() {
            AuthState::Authenticated(me) if !me.csrf_token.is_empty() => Some(me.csrf_token),
            _ => None,
        }
    }

    pub fn is_admin(self) -> bool {
        matches!(
            self.auth.get(),
            AuthState::Authenticated(ref me) if me.user.role == UserRole::Admin
        )
    }

    pub fn is_admin_untracked(self) -> bool {
        matches!(
            self.auth.get_untracked(),
            AuthState::Authenticated(ref me) if me.user.role == UserRole::Admin
        )
    }

    pub fn set_authenticated(self, me: AuthMeResponse) {
        let _ = self.auth.try_set(AuthState::Authenticated(Box::new(me)));
        let _ = self.policy_mutates_bytes.try_set(None);
    }

    pub fn clear_auth(self) {
        let _ = self.auth.try_set(AuthState::Unauthenticated);
        let _ = self.policy_mutates_bytes.try_set(None);
    }

    pub fn handle_api_error(self, err: &ApiError) {
        if err.is_unauthorized() {
            self.clear_auth();
        }
        self.toast(ToastKind::Error, err.display_message());
    }

    pub fn toast(self, kind: ToastKind, message: impl Into<String>) {
        let Some(id) = self.next_toast_id.try_get_untracked() else {
            return;
        };
        let _ = self.next_toast_id.try_set(id.wrapping_add(1));
        let item = ToastItem {
            id,
            kind,
            message: message.into(),
        };
        let _ = self.toasts.try_update(|list| {
            list.push(item);
            if list.len() > 5 {
                let extra = list.len() - 5;
                list.drain(0..extra);
            }
        });
        let toasts = self.toasts;
        js::set_timeout_once(3800, move || {
            let _ = toasts.try_update(|list| list.retain(|t| t.id != id));
        });
    }

    pub fn dismiss_toast(self, id: u32) {
        let _ = self.toasts.try_update(|list| list.retain(|t| t.id != id));
    }

    pub fn bootstrap(self) {
        spawn_local(async move {
            if let Ok(settings) = api::public_settings().await {
                let _ = self.public_settings.try_set(Some(settings));
            }
            match api::setup_status().await {
                Ok(status) if !status.initialized => {
                    let _ = self.auth.try_set(AuthState::NeedsSetup(status));
                    return;
                }
                _ => {}
            }
            match api::auth_me().await {
                Ok(me) => self.set_authenticated(me),
                Err(_) => {
                    let _ = self.auth.try_set(AuthState::Unauthenticated);
                }
            }
        });
    }

    pub fn reload_public_settings(self) {
        spawn_local(async move {
            if let Ok(settings) = api::public_settings().await {
                let _ = self.public_settings.try_set(Some(settings));
            }
        });
    }

    pub fn logout(self) {
        let csrf = self.csrf_token().unwrap_or_default();
        spawn_local(async move {
            let _ = api::logout(&csrf).await;
            self.clear_auth();
        });
    }
}

pub fn use_app_state() -> AppState {
    expect_context::<AppState>()
}
