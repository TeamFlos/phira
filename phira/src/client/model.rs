mod chart;
pub use chart::*;

mod collection;
pub use collection::*;

mod event;
pub use event::*;

mod message;
pub use message::*;

mod record;
pub use record::*;

mod user;
pub use user::*;

use super::{basic_client_builder, send_raw, Client, API_URL, CLIENT_TOKEN};
use crate::{
    dir, get_data,
    images::{THUMBNAIL_HEIGHT, THUMBNAIL_WIDTH},
};
use anyhow::{bail, ensure, Context, Result};
use bytes::Bytes;
use image::DynamicImage;
use lru::LruCache;
use once_cell::sync::Lazy;
use reqwest::{header, redirect::Policy, Response, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize, Serializer};
use std::{
    any::Any,
    collections::HashMap,
    marker::PhantomData,
    sync::{Arc, Mutex},
};

pub(crate) type ObjectMap<T> = LruCache<i32, Arc<T>>;
type CacheMap = HashMap<&'static str, Arc<Mutex<Box<dyn Any + Send + Sync>>>>;
static CACHES: Lazy<Mutex<CacheMap>> = Lazy::new(Mutex::default);

pub(crate) fn obtain_map_cache<T: Object + 'static>() -> Arc<Mutex<Box<dyn Any + Send + Sync>>> {
    let mut caches = CACHES.lock().unwrap();
    Arc::clone(
        caches
            .entry(T::QUERY_PATH)
            .or_insert_with(|| Arc::new(Mutex::new(Box::new(ObjectMap::<T>::new(64.try_into().unwrap()))))),
    )
}

pub trait Object: Clone + DeserializeOwned + Send + Sync {
    const QUERY_PATH: &'static str;

    fn id(&self) -> i32;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "String")]
#[serde(into = "String")]
pub struct MusicPosition {
    pub seconds: u32,
}
impl TryFrom<String> for MusicPosition {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let seconds = || -> Option<u32> {
            let mut it = value.splitn(3, ':');
            let mut res = it.next()?.parse::<u32>().ok()?;
            res = res * 60 + it.next()?.parse::<u32>().ok()?;
            res = res * 60 + it.next()?.parse::<u32>().ok()?;
            Some(res)
        }()
        .ok_or("illegal position")?;
        Ok(MusicPosition { seconds })
    }
}
impl From<MusicPosition> for String {
    fn from(value: MusicPosition) -> Self {
        format!("00:00:{:02}", value.seconds)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "u8")]
#[repr(u8)]
#[allow(dead_code)]
pub enum LevelType {
    EZ = 0,
    HD,
    IN,
    AT,
    SP,
}
impl TryFrom<u8> for LevelType {
    type Error = String;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        use LevelType::*;
        Ok(match value {
            0 => EZ,
            1 => HD,
            2 => IN,
            3 => AT,
            4 => SP,
            x => {
                return Err(format!("illegal level type: {x}"));
            }
        })
    }
}

#[derive(Debug)]
pub struct Ptr<T> {
    pub id: i32,
    _marker: PhantomData<T>,
}
impl<T: Object + 'static> Clone for Ptr<T> {
    fn clone(&self) -> Self {
        Self::new(self.id)
    }
}
impl<T: Object + 'static> From<i32> for Ptr<T> {
    fn from(value: i32) -> Self {
        Self::new(value)
    }
}

impl<T: Object + 'static> Ptr<T> {
    pub fn new(id: i32) -> Self {
        Self { id, _marker: PhantomData }
    }

    #[inline]
    pub async fn fetch(&self) -> Result<Arc<T>> {
        Client::fetch(self.id).await
    }

    #[inline]
    pub async fn fetch_opt(&self) -> Result<Option<Arc<T>>> {
        Client::fetch_opt(self.id).await
    }

    pub async fn load(&self) -> Result<Arc<T>> {
        // sync locks can not be held accross await point
        {
            let map = obtain_map_cache::<T>();
            let mut guard = map.lock().unwrap();
            let Some(actual_map) = guard.downcast_mut::<ObjectMap<T>>() else {
                unreachable!()
            };
            if let Some(value) = actual_map.get(&self.id) {
                return Ok(Arc::clone(value));
            }
            drop(guard);
            drop(map);
        }
        self.fetch().await
    }
}
impl<T: Object + 'static> Serialize for Ptr<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i32(self.id)
    }
}
impl<'de, T: Object + 'static> Deserialize<'de> for Ptr<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        i32::deserialize(deserializer).map(Self::new)
    }
}

pub static CACHE_DIR: Lazy<String> = Lazy::new(|| format!("{}/http-cache", dir::cache().unwrap_or_else(|_| ".".to_owned())));

struct FileRequest {
    url: Url,
    authenticated: bool,
}

impl FileRequest {
    fn new(url: &str, enable_anys: bool) -> Result<Self> {
        let mut url = Url::parse(url)?;
        let origin = url.origin().ascii_serialization();
        if enable_anys && origin == API_URL {
            if let Some(path) = url.path().strip_prefix("/files/") {
                url.set_path(&format!("/anys/{path}"));
            }
        }
        // Event UML can reference the alternate API origin as well as third-party files.
        let authenticated = matches!(origin.as_str(), API_URL | "https://api.phira.cn");
        Ok(Self { url, authenticated })
    }

    fn redirect(&mut self, location: Option<&header::HeaderValue>, gateway: &str) -> Result<()> {
        let location = location.context("file redirect missing Location")?;
        // Some CDNs send raw UTF-8 in Location. HeaderValue::to_str requires ASCII,
        // whereas Url::join can encode the path and resolve relative references.
        let location = std::str::from_utf8(location.as_bytes()).context("invalid file redirect encoding")?.trim();
        ensure!(!location.is_empty(), "empty file redirect");
        let next = if let Some(cid) = location.strip_prefix("anys://") {
            ensure!(!cid.is_empty(), "missing anys content ID");
            Url::parse(&format!("{}/{cid}", gateway.trim_end_matches('/')))?
        } else {
            self.url.join(location)?
        };
        ensure!(matches!(next.scheme(), "http" | "https"), "unsupported file redirect scheme");
        ensure!(next.username().is_empty() && next.password().is_none(), "unexpected credentials in file redirect");
        self.authenticated &= next.origin() == self.url.origin();
        self.url = next;
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct File {
    pub url: String,
}
impl File {
    async fn fetch_raw(&self) -> Result<Response> {
        const MAX_REDIRECTS: usize = 10;
        let client = basic_client_builder().redirect(Policy::none()).build()?;
        let mut file = FileRequest::new(&self.url, get_data().enable_anys)?;
        for _ in 0..=MAX_REDIRECTS {
            let mut request = client.get(file.url.clone());
            if file.authenticated {
                if let Some(token) = CLIENT_TOKEN.load().as_ref() {
                    request = request.bearer_auth(token);
                }
            }
            let response = send_raw(request).await?;
            if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                return Ok(response);
            }
            file.redirect(response.headers().get(header::LOCATION), &get_data().anys_gateway)?;
        }
        bail!("too many file redirects")
    }

    pub async fn fetch(&self) -> Result<Bytes> {
        match cacache::read(&*CACHE_DIR, &self.url).await {
            Ok(data) => Ok(data.into()),
            Err(cacache::Error::EntryNotFound(..)) => {
                let resp = self.fetch_raw().await?;
                if !resp.status().is_success() {
                    bail!("{}", resp.text().await?);
                } else {
                    let bytes = resp.error_for_status()?.bytes().await?;
                    cacache::write(&*CACHE_DIR, &self.url, &bytes).await?;
                    Ok(bytes)
                }
            }
            Err(err) => Err(err.into()),
        }
    }

    pub async fn load_image(&self) -> Result<DynamicImage> {
        Ok(image::load_from_memory(&self.fetch().await?)?)
    }

    pub async fn load_thumbnail(&self) -> Result<DynamicImage> {
        if self.url.starts_with("https://phira.mivik.cn/") {
            File {
                url: format!("{}?imageView/0/w/{THUMBNAIL_WIDTH}/h/{THUMBNAIL_HEIGHT}", self.url),
            }
            .load_image()
            .await
        } else if self.url.starts_with("https://files.phira.cn/") || self.url.starts_with("https://phira.5wyxi.com/files/") {
            File {
                url: format!("{}.thumbnail", self.url),
            }
            .load_image()
            .await
        } else {
            self.load_image().await
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Character {
    pub id: String,
    pub name: String,
    pub intro: String,
    pub illust: String,
    pub artist: String,
    pub designer: String,

    #[serde(default)]
    pub name_size: Option<f32>,

    #[serde(default)]
    pub baseline: bool,

    #[serde(default)]
    pub illu_adjust: (f32, f32, f32, f32),

    #[serde(skip)]
    name_en: Option<String>,
}
impl Default for Character {
    fn default() -> Self {
        Self {
            id: "shee".to_owned(),
            name: ttl!("main-character-name").into_owned(),
            intro: ttl!("main-character-intro").into_owned(),
            illust: "@".to_owned(),
            artist: "清水QR".to_owned(),
            designer: "清水QR".to_owned(),

            name_size: None,

            baseline: false,

            illu_adjust: (0., 0., 0., 0.),

            name_en: None,
        }
    }
}
impl Character {
    pub fn name_en(&mut self) -> &str {
        if self.name_en.is_none() {
            let words = self.id.split('_');
            let mut name_en = String::new();
            for word in words {
                let (first, rest) = word.split_at(1);
                name_en.push_str(&first.to_uppercase());
                name_en.push_str(rest);
                name_en.push(' ');
            }
            if !name_en.is_empty() {
                name_en.pop();
            }
            self.name_en = Some(name_en);
        }
        self.name_en.as_ref().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::FileRequest;
    use reqwest::header::HeaderValue;

    #[test]
    fn event_file_redirect_encodes_unicode_and_preserves_signed_query() {
        let mut file = FileRequest::new("https://api.phira.cn/files/events/ltc2024/%E4%B8%8B.png", false).unwrap();
        assert!(file.authenticated);
        let location = HeaderValue::from_bytes("https://cdn.example/events/下.png?sign=a%2Fb&t=123".as_bytes()).unwrap();
        file.redirect(Some(&location), "").unwrap();
        assert_eq!(file.url.as_str(), "https://cdn.example/events/%E4%B8%8B.png?sign=a%2Fb&t=123");
        assert!(!file.authenticated);
        file.redirect(Some(&HeaderValue::from_static("../preview.ogg")), "").unwrap();
        assert_eq!(file.url.as_str(), "https://cdn.example/preview.ogg");
        assert!(!file.authenticated);
    }

    #[test]
    fn file_authentication_stays_on_the_original_api_origin() {
        let mut file = FileRequest::new("https://phira.5wyxi.com/files/a", false).unwrap();
        file.redirect(Some(&HeaderValue::from_static("b")), "").unwrap();
        assert_eq!(file.url.path(), "/files/b");
        assert!(file.authenticated);
        file.redirect(Some(&HeaderValue::from_static("//phira.5wyxi.com:8443/b")), "").unwrap();
        assert!(!file.authenticated);
        assert!(!FileRequest::new("https://third-party.example/image", false).unwrap().authenticated);
    }

    #[test]
    fn anys_redirect_preserves_case_and_gateway_path() {
        let mut file = FileRequest::new("https://phira.5wyxi.com/files/a?x=1", true).unwrap();
        assert_eq!(file.url.as_str(), "https://phira.5wyxi.com/anys/a?x=1");
        file.redirect(Some(&HeaderValue::from_static("anys://AbC")), "https://gateway.example/path/")
            .unwrap();
        assert_eq!(file.url.as_str(), "https://gateway.example/path/AbC");
        assert!(!file.authenticated);
    }

    #[test]
    fn invalid_file_locations_return_errors() {
        let mut file = FileRequest::new("https://example.org/file", false).unwrap();
        assert!(file.redirect(None, "").is_err());
        for raw in ["", "anys://", "file:///tmp/a", "https://user@cdn.example/a", "https://["] {
            assert!(file.redirect(Some(&HeaderValue::from_static(raw)), "https://gateway.example").is_err());
        }
        assert!(file.redirect(Some(&HeaderValue::from_bytes(&[0xff]).unwrap()), "").is_err());
    }
}
