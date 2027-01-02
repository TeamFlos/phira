use crate::scene::TEX_ICON_BACK;
use anyhow::Result;
use macroquad::{prelude::Texture2D, texture::load_texture};

pub struct Icons {
    pub icon: Texture2D,
    pub play: Texture2D,
    pub medal: Texture2D,
    pub respack: Texture2D,
    pub msg: Texture2D,
    pub settings: Texture2D,
    pub back: Texture2D,
    pub lang: Texture2D,
    pub download: Texture2D,
    pub user: Texture2D,
    pub info: Texture2D,
    pub delete: Texture2D,
    pub menu: Texture2D,
    pub edit: Texture2D,
    pub ldb: Texture2D,
    pub close: Texture2D,
    pub search: Texture2D,
    pub order: Texture2D,
    pub filter: Texture2D,
    pub r#mod: Texture2D,
    pub star: Texture2D,
    pub star_outline: Texture2D,
    pub heart: Texture2D,
    pub heart_outline: Texture2D,
    pub cloud_none: Texture2D,
    pub cloud_check: Texture2D,
    pub plus: Texture2D,
    pub select: Texture2D,
    pub export: Texture2D,

    #[cfg(feature = "hykb")]
    pub hykb: Texture2D,

    pub r#abstract: Texture2D,
}

impl Icons {
    pub async fn new() -> Result<Self> {
        Ok(Self {
            icon: load_texture("icon.png").await?,
            play: load_texture("resume.png").await?,
            medal: load_texture("medal.png").await?,
            respack: load_texture("respack.png").await?,
            msg: load_texture("message.png").await?,
            settings: load_texture("settings.png").await?,
            lang: load_texture("language.png").await?,
            back: TEX_ICON_BACK.with(|it| it.borrow().clone().unwrap()),
            download: load_texture("download.png").await?,
            user: load_texture("user.png").await?,
            info: load_texture("info.png").await?,
            delete: load_texture("delete.png").await?,
            menu: load_texture("menu.png").await?,
            edit: load_texture("edit.png").await?,
            ldb: load_texture("leaderboard.png").await?,
            close: load_texture("close.png").await?,
            search: load_texture("search.png").await?,
            order: load_texture("order.png").await?,
            filter: load_texture("filter.png").await?,
            r#mod: load_texture("mod.png").await?,
            star: load_texture("star.png").await?,
            star_outline: load_texture("star_outline.png").await?,
            heart: load_texture("heart.png").await?,
            heart_outline: load_texture("heart_outline.png").await?,
            cloud_none: load_texture("cloud_none.png").await?,
            cloud_check: load_texture("cloud_check.png").await?,
            plus: load_texture("plus.png").await?,
            select: load_texture("select.png").await?,
            export: load_texture("export.png").await?,

            #[cfg(feature = "hykb")]
            hykb: load_texture("hykb.png").await?,

            r#abstract: load_texture("abstract.jpg").await?,
        })
    }
}
