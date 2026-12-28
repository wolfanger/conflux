//! Camera backgrounds and effects, after Rusty Teams (`crates/app-call-model/src/background.rs`,
//! `set_call_background` / `set_call_effects` in `crates/app-state/src/call/actions.rs`,
//! `CameraPreview::sync_background` in `crates/app-call-model/src/preview.rs`): None, Blur,
//! Microsoft's default pictures (fetched at run time into the cache, nothing of Microsoft's ships
//! with the app) and up to six pictures of your own; Mirror my video, Auto framing, Adjust
//! brightness and Soft focus. The choices are kept in the account's cache under Rusty Teams' keys.

use crate::i18n::{gettext, gettext_noop, pgettext};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use calling::blur::BlurSettings;
use calling::{
    BackgroundCache, BackgroundChoice, BackgroundPicture, CameraEffects, DefaultBackground,
};
use store::Store;

pub const BACKGROUND_KEY: &str = "call_background";
pub const CUSTOM_BACKGROUNDS_KEY: &str = "call_background_custom";
pub const EFFECTS_KEY: &str = "call_camera_effects";
/// Rusty Teams shows the first twelve of Microsoft's pictures.
pub const SHOWN_IMAGES: usize = 12;
const MAX_CUSTOM: usize = 6;
const DEFAULT_PREFIX: &str = "default:";
const FILE_PREFIX: &str = "file:";
const CACHE_DIR: &str = "call-backgrounds";
/// Settings › Devices › Soft focus strength, as Rusty Teams' `SOFT_FOCUS_LEVELS`.
/// Labels in English: Preferences translates them.
pub const SOFT_FOCUS_LEVELS: [(&str, u8); 3] = [
    (gettext_noop("Low"), 25),
    (gettext_noop("Medium"), 50),
    (gettext_noop("High"), 75),
];
pub fn none() -> String {
    pgettext("background effect", "None")
}

pub fn blur() -> String {
    gettext("Blur")
}

pub fn pick_image() -> String {
    gettext("Pick a JPG or PNG picture")
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BackgroundPick {
    #[default]
    None,
    Blur,
    Default(String),
    Custom(PathBuf),
}

impl BackgroundPick {
    pub fn to_meta(&self) -> String {
        match self {
            BackgroundPick::None => "none".to_owned(),
            BackgroundPick::Blur => "blur".to_owned(),
            BackgroundPick::Default(id) => format!("{DEFAULT_PREFIX}{id}"),
            BackgroundPick::Custom(path) => format!("{FILE_PREFIX}{}", path.display()),
        }
    }

    pub fn from_meta(value: &str) -> Self {
        match value {
            "blur" | "1" => BackgroundPick::Blur,
            other => match (
                other.strip_prefix(DEFAULT_PREFIX),
                other.strip_prefix(FILE_PREFIX),
            ) {
                (Some(id), _) if !id.is_empty() => BackgroundPick::Default(id.to_owned()),
                (_, Some(path)) if !path.is_empty() => BackgroundPick::Custom(PathBuf::from(path)),
                _ => BackgroundPick::None,
            },
        }
    }
}

/// The overloaded-computer banner offers to turn effects off only while a background is on,
/// as Rusty Teams' `CallModel::health_banner`.
pub fn effects_on(pick: &BackgroundPick) -> bool {
    *pick != BackgroundPick::None
}

/// "Turn off effects": no background, no framing, brightness or soft focus; the mirror stays,
/// as Rusty Teams' `turn_off_call_effects`.
pub fn turned_off(effects: CameraEffects) -> CameraEffects {
    CameraEffects {
        auto_framing: false,
        adjust_brightness: false,
        soft_focus: false,
        ..effects
    }
}

/// The soft focus level shown for a strength: the nearest of Low, Medium and High.
pub fn soft_focus_level(strength: u8) -> usize {
    SOFT_FOCUS_LEVELS
        .iter()
        .enumerate()
        .min_by_key(|(_, (_, level))| level.abs_diff(strength))
        .map_or(1, |(index, _)| index)
}

pub fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["jpg", "jpeg", "png"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

/// Newest first, each once, at most six.
pub fn add_custom(customs: &mut Vec<PathBuf>, path: PathBuf) {
    customs.retain(|known| *known != path);
    customs.insert(0, path);
    customs.truncate(MAX_CUSTOM);
}

fn meta(store: &Store, key: &str) -> Option<String> {
    store.meta(key).ok().flatten()
}

fn save(store: &Store, key: &str, value: &str) {
    if let Err(error) = store.set_meta(key, value) {
        log::warn!("calls: {key} not saved: {error}");
    }
}

pub fn load_background(store: &Store) -> BackgroundPick {
    meta(store, BACKGROUND_KEY).map_or(BackgroundPick::None, |value| {
        BackgroundPick::from_meta(&value)
    })
}

pub fn save_background(store: &Store, pick: &BackgroundPick) {
    save(store, BACKGROUND_KEY, &pick.to_meta());
}

pub fn load_customs(store: &Store) -> Vec<PathBuf> {
    meta(store, CUSTOM_BACKGROUNDS_KEY).map_or_else(Vec::new, |value| {
        value
            .lines()
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()
    })
}

pub fn save_customs(store: &Store, customs: &[PathBuf]) {
    let joined: Vec<String> = customs
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    save(store, CUSTOM_BACKGROUNDS_KEY, &joined.join("\n"));
}

pub fn load_effects(store: &Store) -> CameraEffects {
    meta(store, EFFECTS_KEY).map_or_else(CameraEffects::default, |value| {
        CameraEffects::from_meta(&value)
    })
}

pub fn save_effects(store: &Store, effects: CameraEffects) {
    save(store, EFFECTS_KEY, &effects.to_meta());
}

/// Microsoft's pictures as far as they are in the cache, as Rusty Teams' `BackgroundLibrary`.
pub struct Library {
    pub cache: BackgroundCache,
    pub images: Vec<DefaultBackground>,
    pub refreshing: bool,
    downloading: HashSet<String>,
}

impl Library {
    pub fn new(directory: PathBuf) -> Library {
        let cache = BackgroundCache::new(directory);
        let images = cache.cached_catalog();
        Library {
            cache,
            images,
            refreshing: false,
            downloading: HashSet::new(),
        }
    }

    pub fn in_data_dir() -> Library {
        Library::new(crate::paths::data_dir().join(CACHE_DIR))
    }

    pub fn shown(&self) -> &[DefaultBackground] {
        &self.images[..self.images.len().min(SHOWN_IMAGES)]
    }

    pub fn thumbnail(&self, image: &DefaultBackground) -> Option<PathBuf> {
        Some(self.cache.thumbnail_path(image)).filter(|path| path.exists())
    }

    fn find(&self, id: &str) -> Option<&DefaultBackground> {
        self.images.iter().find(|image| image.id == id)
    }

    fn cached_image(&self, id: &str) -> Option<PathBuf> {
        let image = self.find(id)?;
        Some(self.cache.image_path(image)).filter(|path| path.exists())
    }

    /// The picture to fetch for a pick, once: previews and a call share the cache file.
    pub fn begin_download(&mut self, pick: &BackgroundPick) -> Option<DefaultBackground> {
        let BackgroundPick::Default(id) = pick else {
            return None;
        };
        let image = self.find(id)?.clone();
        if self.cache.image_path(&image).exists() || !self.downloading.insert(id.clone()) {
            return None;
        }
        Some(image)
    }

    pub fn finish_download(&mut self, id: &str) {
        self.downloading.remove(id);
    }

    pub fn needs_refresh(&self) -> bool {
        !self.refreshing
            && (self.images.is_empty()
                || self
                    .shown()
                    .iter()
                    .any(|image| self.thumbnail(image).is_none()))
    }

    /// What the camera gets for a pick; none while a default picture is not downloaded yet.
    pub fn choice_for(&self, pick: &BackgroundPick) -> Option<BackgroundChoice> {
        match pick {
            BackgroundPick::None => Some(BackgroundChoice::None),
            BackgroundPick::Blur => Some(BackgroundChoice::Blur),
            BackgroundPick::Custom(path) => Some(BackgroundChoice::Image(path.clone())),
            BackgroundPick::Default(id) => self.cached_image(id).map(BackgroundChoice::Image),
        }
    }

    /// The pick as menus and Settings name it.
    pub fn name(&self, pick: &BackgroundPick) -> String {
        match pick {
            BackgroundPick::None => none(),
            BackgroundPick::Blur => blur(),
            BackgroundPick::Default(id) => self
                .find(id)
                .map_or_else(|| gettext("Picture"), |image| image.name.clone()),
            BackgroundPick::Custom(path) => file_name(path),
        }
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

const DEMO_NAMES: [&str; SHOWN_IMAGES] = [
    "Office",
    "Loft",
    "Library",
    "Beach",
    "Forest",
    "Sunset",
    "Studio",
    "Garden",
    "Cafe",
    "Mountains",
    "Cabin",
    "City",
];
const DEMO_THUMBNAIL: (u32, u32) = (96, 54);
const DEMO_IMAGE: (u32, u32) = (640, 360);

/// Rusty Teams' demo pictures: a gradient per name, nothing downloaded.
fn demo_gradient(index: usize, (width, height): (u32, u32)) -> image::RgbImage {
    let hue = index as f32 / SHOWN_IMAGES as f32;
    let channel = |offset: f32, row: f32| {
        (((hue + offset).fract() * 0.55 + 0.25 + row * 0.2) * 255.).min(255.) as u8
    };
    image::RgbImage::from_fn(width, height, |_, row| {
        let row = row as f32 / height as f32;
        image::Rgb([
            channel(0., row),
            channel(0.33, row),
            channel(0.66, 1. - row),
        ])
    })
}

/// The demo's library, painted into `folder` (the demo's own folder of this process, removed
/// on exit), as Rusty Teams' `demo_library`.
pub fn demo_library(folder: &Path) -> Library {
    let mut library = Library::new(folder.join(CACHE_DIR));
    library.images = DEMO_NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| DefaultBackground {
            id: format!("demo_{index}"),
            name: (*name).to_owned(),
            image_url: format!("https://demo.invalid/images/demo_{index}.png"),
            thumbnail_url: format!("https://demo.invalid/thumbnails/demo_{index}.png"),
        })
        .collect();
    for (index, image) in library.images.iter().enumerate() {
        for (path, size) in [
            (library.cache.thumbnail_path(image), DEMO_THUMBNAIL),
            (library.cache.image_path(image), DEMO_IMAGE),
        ] {
            if path.exists() {
                continue;
            }
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(error) = demo_gradient(index, size).save(&path) {
                log::warn!("demo background {}: {error}", shown_name(&path));
            }
        }
    }
    library
}

/// Puts a background choice on a camera's effect settings, as Rusty Teams' preview does
/// (`CameraPreview::sync_background`): the camera stays covered while a picture loads, and a
/// newer choice wins over a slower load. The request check and the change of the settings
/// happen under one lock, so a load that finishes late cannot overwrite a newer choice.
#[derive(Clone, Default)]
pub struct BackgroundApplier {
    latest: Arc<Mutex<BackgroundRequest>>,
}

#[derive(Default)]
struct BackgroundRequest {
    id: u64,
    /// The newest picture could not be used: the camera stays covered.
    failed: bool,
}

impl BackgroundApplier {
    pub fn apply(&self, blur: &Arc<BlurSettings>, choice: BackgroundChoice) {
        let mut latest = self.latest.lock().expect("background request lock");
        latest.id += 1;
        latest.failed = false;
        match choice {
            BackgroundChoice::None | BackgroundChoice::Blur => {
                blur.set_picture(None);
                blur.set_enabled(choice == BackgroundChoice::Blur);
            }
            BackgroundChoice::Pending => blur.wait_for_background(),
            BackgroundChoice::Image(path) => {
                blur.wait_for_background();
                let (request, blur, latest) = (latest.id, blur.clone(), self.latest.clone());
                std::thread::spawn(move || {
                    let picture = BackgroundPicture::load(&path);
                    let mut latest = latest.lock().expect("background request lock");
                    if latest.id != request {
                        return;
                    }
                    match picture {
                        Ok(picture) => {
                            blur.set_picture(Some(Arc::new(picture)));
                            blur.set_enabled(true);
                        }
                        // The camera stays covered: a background was asked for.
                        Err(error) => {
                            latest.failed = true;
                            log::warn!("background {}: {error}", shown_name(&path));
                        }
                    }
                });
            }
        }
    }

    /// The newest picture could not be used (Rusty Teams' `background_failed`).
    pub fn failed(&self) -> bool {
        self.latest.lock().expect("background request lock").failed
    }
}

/// A picture as the log names it: the file's name, not where it lies.
fn shown_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pick_survives_the_round_trip_through_the_store_value() {
        for pick in [
            BackgroundPick::None,
            BackgroundPick::Blur,
            BackgroundPick::Default("abc".to_owned()),
            BackgroundPick::Custom(PathBuf::from("/pictures/beach.png")),
        ] {
            assert_eq!(BackgroundPick::from_meta(&pick.to_meta()), pick);
        }
        assert_eq!(BackgroundPick::from_meta("1"), BackgroundPick::Blur);
        assert_eq!(BackgroundPick::from_meta("default:"), BackgroundPick::None);
        assert_eq!(BackgroundPick::from_meta("nonsense"), BackgroundPick::None);
    }

    #[test]
    fn own_pictures_are_newest_first_once_and_at_most_six() {
        let mut customs = Vec::new();
        for index in 0..8 {
            add_custom(&mut customs, PathBuf::from(format!("/p/{index}.png")));
        }
        add_custom(&mut customs, PathBuf::from("/p/4.png"));
        assert_eq!(customs.len(), 6);
        assert_eq!(customs[0], PathBuf::from("/p/4.png"));
        assert_eq!(customs[1], PathBuf::from("/p/7.png"));
        assert_eq!(
            customs
                .iter()
                .filter(|path| path.ends_with("4.png"))
                .count(),
            1
        );
    }

    #[test]
    fn only_jpg_and_png_are_pictures() {
        assert!(is_image_file(Path::new("/a/b.JPG")));
        assert!(is_image_file(Path::new("b.jpeg")));
        assert!(is_image_file(Path::new("b.png")));
        assert!(!is_image_file(Path::new("b.gif")));
        assert!(!is_image_file(Path::new("png")));
    }

    #[test]
    fn turning_effects_off_keeps_the_mirror_and_the_strength() {
        let effects = CameraEffects {
            mirror: false,
            auto_framing: true,
            adjust_brightness: true,
            soft_focus: true,
            soft_focus_strength: 75,
        };
        let off = turned_off(effects);
        assert!(!off.alters_frame());
        assert!(!off.mirror);
        assert_eq!(off.soft_focus_strength, 75);
    }

    #[test]
    fn the_cpu_banner_counts_a_background_as_effects() {
        assert!(!effects_on(&BackgroundPick::None));
        assert!(effects_on(&BackgroundPick::Blur));
        assert!(effects_on(&BackgroundPick::Custom(PathBuf::from("/a.png"))));
    }

    #[test]
    fn soft_focus_strengths_map_to_the_nearest_level() {
        assert_eq!(soft_focus_level(25), 0);
        assert_eq!(soft_focus_level(50), 1);
        assert_eq!(soft_focus_level(80), 2);
        assert_eq!(soft_focus_level(0), 0);
    }

    #[test]
    fn a_default_picture_waits_for_its_download() {
        let folder = tempfile::tempdir().expect("folder");
        let mut library = Library::new(folder.path().to_owned());
        library.images = vec![DefaultBackground {
            id: "a".to_owned(),
            name: "Office".to_owned(),
            image_url: "https://example.com/a.png".to_owned(),
            thumbnail_url: "https://example.com/a-thumb.png".to_owned(),
        }];
        let pick = BackgroundPick::Default("a".to_owned());
        assert_eq!(library.choice_for(&pick), None);
        assert_eq!(library.name(&pick), "Office");
        assert!(library.begin_download(&pick).is_some());
        assert!(
            library.begin_download(&pick).is_none(),
            "one download at a time"
        );
        let path = library.cache.image_path(&library.images[0]);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(&path, b"x").expect("picture");
        assert_eq!(
            library.choice_for(&pick),
            Some(BackgroundChoice::Image(path))
        );
        assert_eq!(
            library.choice_for(&BackgroundPick::Blur),
            Some(BackgroundChoice::Blur)
        );
    }

    /// Waits for the loading thread a while; the result must hold, not appear late.
    fn settled(applier: &BackgroundApplier, want_failed: bool) -> bool {
        for _ in 0..100 {
            if applier.failed() == want_failed {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_picture_that_does_not_load_says_so_and_keeps_the_camera_covered() {
        let folder = tempfile::tempdir().expect("folder");
        let (applier, blur) = (
            BackgroundApplier::default(),
            Arc::new(BlurSettings::default()),
        );
        applier.apply(
            &blur,
            BackgroundChoice::Image(folder.path().join("missing.png")),
        );
        assert!(settled(&applier, true));
        applier.apply(&blur, BackgroundChoice::Blur);
        assert!(!applier.failed());
        assert!(blur.enabled());
    }

    #[test]
    fn a_newer_choice_wins_over_an_earlier_load() {
        let folder = tempfile::tempdir().expect("folder");
        let (applier, blur) = (
            BackgroundApplier::default(),
            Arc::new(BlurSettings::default()),
        );
        applier.apply(
            &blur,
            BackgroundChoice::Image(folder.path().join("missing.png")),
        );
        applier.apply(&blur, BackgroundChoice::None);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!applier.failed());
        assert!(!blur.enabled());
    }

    #[test]
    fn the_demo_library_paints_its_pictures() {
        let folder = tempfile::tempdir().expect("folder");
        let library = demo_library(folder.path());
        assert!(
            library
                .cache
                .thumbnail_path(&library.images[0])
                .starts_with(folder.path())
        );
        assert_eq!(library.shown().len(), SHOWN_IMAGES);
        assert!(
            library
                .shown()
                .iter()
                .all(|image| library.thumbnail(image).is_some())
        );
        assert!(
            library
                .choice_for(&BackgroundPick::Default("demo_3".to_owned()))
                .is_some()
        );
    }
}
