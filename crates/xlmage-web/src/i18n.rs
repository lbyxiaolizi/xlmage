//! Bilingual i18n (`zh-CN` default / `en-US`) powered by `leptos_i18n 0.6.4`.

leptos_i18n::declare_locales! {
    path: leptos_i18n,
    default: "zh",
    locales: ["zh", "en"],
    zh: {
        app_title: "xlmage 管理后台",
        nav_workspace: "工作台",
        nav_admin: "系统管理",
        nav_dashboard: "概览",
        nav_upload: "批量上传",
        nav_images: "图库",
        nav_albums: "相册",
        nav_shares: "分享链接",
        nav_tokens: "Token 与导出",
        nav_strategies: "存储策略",
        nav_groups: "角色组",
        nav_users: "用户管理",
        nav_jobs: "异步任务",
        nav_audit: "审计日志",
        nav_settings: "系统设置",
        cmdk_placeholder: "搜索页面、图片或相册…",
        cmdk_trigger: "搜索或跳转…",
        theme_light: "浅色",
        theme_dark: "深色",
        logout: "退出登录",
        login_title: "登录 xlmage",
        login_subtitle: "使用管理员或用户账号登录管理后台",
        setup_title: "首次启动初始化",
        setup_subtitle: "创建首个管理员账号并初始化默认本地存储策略",
        username_or_email: "用户名或邮箱",
        username: "用户名",
        email: "邮箱",
        password: "密码",
        login_btn: "登录",
        setup_token: "初始化令牌 (Setup Token)",
        local_storage_root: "本地存储目录",
        public_base_url: "公网访问基址 (可选)",
        init_btn: "完成初始化",
        save: "保存",
        cancel: "取消",
        create: "新建",
        edit: "编辑",
        delete: "删除",
        revoke: "撤销",
        copy: "复制",
        download: "下载",
        refresh: "刷新",
        retry: "重试",
        search: "搜索",
        prev_page: "上一页",
        next_page: "下一页",
        loading: "加载中…",
        empty: "暂无数据",
        confirm: "确认",
        close: "关闭",
        all: "全部",
        public: "公开",
        private: "私密",
        copied: "已复制到剪贴板",
        copy_failed: "复制失败，请手动复制",
        saved: "已保存",
        deleted: "已删除",
        created: "已创建",
        revoked: "已撤销",
        admin_only: "仅管理员可访问此页面",
        status: "状态",
        actions: "操作",
        visibility: "可见性",
        created_at: "创建时间",
    },
    en: {
        app_title: "xlmage Admin",
        nav_workspace: "Workspace",
        nav_admin: "Administration",
        nav_dashboard: "Overview",
        nav_upload: "Upload",
        nav_images: "Images",
        nav_albums: "Albums",
        nav_shares: "Shares",
        nav_tokens: "Tokens & Exports",
        nav_strategies: "Strategies",
        nav_groups: "Role Groups",
        nav_users: "Users",
        nav_jobs: "Jobs",
        nav_audit: "Audit Logs",
        nav_settings: "Settings",
        cmdk_placeholder: "Jump to page or search images/albums…",
        cmdk_trigger: "Search or jump…",
        theme_light: "Light",
        theme_dark: "Dark",
        logout: "Sign out",
        login_title: "Sign in to xlmage",
        login_subtitle: "Sign in with your username or email",
        setup_title: "First-Run Setup",
        setup_subtitle: "Create the initial admin account and default local storage strategy",
        username_or_email: "Username or Email",
        username: "Username",
        email: "Email",
        password: "Password",
        login_btn: "Sign in",
        setup_token: "Setup Token",
        local_storage_root: "Local Storage Root",
        public_base_url: "Public Base URL (optional)",
        init_btn: "Initialize",
        save: "Save",
        cancel: "Cancel",
        create: "Create",
        edit: "Edit",
        delete: "Delete",
        revoke: "Revoke",
        copy: "Copy",
        download: "Download",
        refresh: "Refresh",
        retry: "Retry",
        search: "Search",
        prev_page: "Previous",
        next_page: "Next",
        loading: "Loading…",
        empty: "No records found",
        confirm: "Confirm",
        close: "Close",
        all: "All",
        public: "Public",
        private: "Private",
        copied: "Copied to clipboard",
        copy_failed: "Copy failed, please copy manually",
        saved: "Saved",
        deleted: "Deleted",
        created: "Created",
        revoked: "Revoked",
        admin_only: "Administrator access required",
        status: "Status",
        actions: "Actions",
        visibility: "Visibility",
        created_at: "Created",
    }
}

pub use self::i18n::{I18nContextProvider, Locale, t, use_i18n};

use std::cell::Cell;

use crate::js;

thread_local! {
    /// Mirror of the active UI locale so `pick_untracked` is safe inside `spawn_local`,
    /// XHR/Worker callbacks, and timers where `Owner::current()` is `None`.
    static CURRENT_LOCALE: Cell<Locale> = const { Cell::new(Locale::zh) };
}

pub fn is_en() -> bool {
    matches!(use_i18n().get_locale(), Locale::en)
}

pub fn pick(zh: &'static str, en: &'static str) -> &'static str {
    if is_en() { en } else { zh }
}

pub fn pick_untracked(zh: &'static str, en: &'static str) -> &'static str {
    if CURRENT_LOCALE.with(|c| matches!(c.get(), Locale::en)) {
        en
    } else {
        zh
    }
}

pub fn init_locale_from_storage() {
    let i18n = use_i18n();
    let loc = match js::ls_get("xlmage_lang").as_deref() {
        Some("en") => Locale::en,
        _ => Locale::zh,
    };
    CURRENT_LOCALE.with(|c| c.set(loc));
    i18n.set_locale(loc);
    js::set_html_attr("lang", if matches!(loc, Locale::en) { "en-US" } else { "zh-CN" });
}

pub fn toggle_locale() {
    let i18n = use_i18n();
    let next = match i18n.get_locale_untracked() {
        Locale::zh => Locale::en,
        Locale::en => Locale::zh,
    };
    CURRENT_LOCALE.with(|c| c.set(next));
    i18n.set_locale(next);
    let code = if matches!(next, Locale::en) { "en" } else { "zh" };
    js::ls_set("xlmage_lang", code);
    js::set_html_attr("lang", if matches!(next, Locale::en) { "en-US" } else { "zh-CN" });
}
