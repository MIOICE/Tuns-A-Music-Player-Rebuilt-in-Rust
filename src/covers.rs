//! 封面：后台下载、本地缓存、像素化，并从中取出整套配色。

use crate::{library::Library, mood::MOODS};
use egui::ColorImage;
use image::{RgbaImage, imageops::{self, FilterType}};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Condvar, Mutex, mpsc::{Receiver, channel}},
    thread,
    time::Duration,
};

pub const HAZE: [u32; 2] = [40, 25];
const THUMB: u32 = 160;
const BIG: u32 = 720;
const PIXELS: u32 = 32;

/// 从封面取出的配色，换掉氛围自带的那套
#[derive(Clone, Debug)]
pub struct Look {
    pub palette: [[f32; 4]; 6],
    pub panel: [f32; 4],
    pub ink: [f32; 4],
    /// 最搭的像素场景（MOODS 的下标）
    pub mood: usize,
}

pub struct Cover {
    pub thumb: ColorImage,
    /// 像素风用的 32×32 版本
    pub pixel: ColorImage,
    pub look: Look,
    /// 极度模糊的版本，做磨砂背景
    pub haze: Vec<[f32; 3]>,
}

enum CoverSource {
    Url(String),
    Local(PathBuf),
}

struct Wish {
    key: String,
    source: CoverSource,
    big: bool,
}

type Wishes = Arc<(Mutex<Vec<Wish>>, Condvar)>;
type Done = (String, Option<(Cover, Option<ColorImage>)>);

pub struct Covers {
    /// None = 正在下载
    ready: RefCell<HashMap<String, Option<Rc<Cover>>>>,
    /// 大图占内存，只留最近几张
    big: RefCell<Vec<(String, Option<Rc<ColorImage>>)>>,
    version: Cell<u32>,
    remote: Option<(Wishes, Receiver<Done>)>,
}

impl Covers {
    pub fn new(remote: bool) -> Self {
        let remote = remote.then(|| {
            let wishes = Wishes::default();
            let (sender, done) = channel();
            let queue = wishes.clone();
            thread::spawn(move || {
                let folder = cache_folder();
                let _ = std::fs::create_dir_all(&folder);
                let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(12))).build().into();
                loop {
                    let wish = {
                        let (list, bell) = &*queue;
                        let mut list = bell.wait_while(list.lock().unwrap(), |list| list.is_empty()).unwrap();
                        list.pop().expect("上面等到了非空") // 后进先出：刚滚动到眼前的先读
                    };
                    let result = fetch(&agent, &folder, &wish);
                    if sender.send((wish.key, result)).is_err() {
                        return;
                    }
                }
            });
            (wishes, done)
        });
        Self { ready: Default::default(), big: Default::default(), version: Cell::new(0), remote }
    }

    /// 封面每多一张加一，界面据此决定要不要重画
    pub fn version(&self) -> u32 {
        self.version.get()
    }

    fn changed(&self) {
        self.version.set(self.version.get() + 1);
    }

    /// 收下后台读好的封面
    pub fn receive(&self) {
        let Some((_, done)) = &self.remote else { return };
        for (key, result) in done.try_iter() {
            let (cover, big) = match result {
                Some((cover, big)) => (cover, big),
                None => {
                    let drawn = drawing(&key);
                    (Cover::new(&drawn), Some(picture(&drawn, BIG, FilterType::Nearest)))
                }
            };
            if let Some(big) = big {
                self.keep_big(key.clone(), Some(Rc::new(big)));
            }
            self.ready.borrow_mut().insert(key, Some(Rc::new(cover)));
            self.changed();
        }
    }

    fn keep_big(&self, key: String, image: Option<Rc<ColorImage>>) {
        let mut big = self.big.borrow_mut();
        big.retain(|(k, _)| *k != key);
        big.push((key, image));
        if big.len() > 3 {
            big.remove(0);
        }
    }

    fn wish(&self, key: &str, url: Option<&str>, local: Option<&Path>, big: bool) {
        let source = url
            .filter(|u| !u.is_empty())
            .map(|u| CoverSource::Url(u.into()))
            .or_else(|| local.map(|p| CoverSource::Local(p.to_path_buf())));
        if let (Some((wishes, _)), Some(source)) = (&self.remote, source) {
            wishes.0.lock().unwrap().push(Wish { key: key.into(), source, big });
            wishes.1.notify_one();
            return;
        }
        let drawn = drawing(key);
        self.ready.borrow_mut().insert(key.into(), Some(Rc::new(Cover::new(&drawn))));
        if big {
            self.keep_big(key.into(), Some(Rc::new(picture(&drawn, BIG, FilterType::Nearest))));
        }
        self.changed();
    }

    /// 某首歌的封面；正在下载时返回 None
    pub fn song(&self, library: &Library, song: usize) -> Option<Rc<Cover>> {
        let item = &library.songs[song];
        let key = item.cover();
        if let Some(known) = self.ready.borrow().get(&key) {
            return known.clone();
        }
        self.ready.borrow_mut().insert(key.clone(), None);
        self.wish(&key, item.cover_url.as_deref(), item.local_path.as_deref(), false);
        self.ready.borrow().get(&key).cloned().flatten()
    }

    /// 某首歌的大图，展开播放页时用
    pub fn big(&self, library: &Library, song: usize) -> Option<Rc<ColorImage>> {
        let item = &library.songs[song];
        let key = item.cover();
        let find = || self.big.borrow().iter().find(|(k, _)| *k == key).map(|(_, image)| image.clone());
        if let Some(known) = find() {
            return known;
        }
        self.keep_big(key.clone(), None);
        self.wish(&key, item.cover_url.as_deref(), item.local_path.as_deref(), true);
        find().flatten()
    }

    /// 歌单封面：用前四张不同的专辑封面拼一张
    pub fn collage(&self, library: &Library, songs: &[usize]) -> Option<(String, Rc<Cover>)> {
        let mut albums: Vec<(String, usize)> = Vec::new();
        for &song in songs {
            let key = library.songs[song].cover();
            if albums.iter().all(|(k, _)| *k != key) {
                albums.push((key, song));
            }
            if albums.len() == 4 {
                break;
            }
        }
        if albums.len() < 4 {
            let (key, song) = albums.first()?;
            return Some((key.clone(), self.song(library, *song)?));
        }
        let key = format!("歌单:{}", albums.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>().join("&"));
        if let Some(Some(known)) = self.ready.borrow().get(&key) {
            return Some((key, known.clone()));
        }
        let parts: Vec<_> = albums.iter().map(|(_, song)| self.song(library, *song)).collect();
        let parts: Vec<Rc<Cover>> = parts.into_iter().collect::<Option<_>>()?;
        let mut sheet = RgbaImage::new(THUMB * 2, THUMB * 2);
        for (i, part) in parts.iter().enumerate() {
            let tile = RgbaImage::from_fn(THUMB, THUMB, |x, y| image::Rgba(part.thumb[(x as usize, y as usize)].to_array()));
            imageops::replace(&mut sheet, &tile, (i as u32 % 2 * THUMB) as i64, (i as u32 / 2 * THUMB) as i64);
        }
        let mut cover = Cover::new(&sheet);
        cover.thumb = picture(&sheet, THUMB * 2, FilterType::Nearest);
        let cover = Rc::new(cover);
        self.ready.borrow_mut().insert(key.clone(), Some(cover.clone()));
        Some((key, cover))
    }
}

fn cache_folder() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("tuns").join("cache").join("covers")
}

/// 在后台线程里运行：先看本机缓存，没有再下载网易云封面或读取本地内嵌/目录封面
fn fetch(agent: &ureq::Agent, folder: &Path, wish: &Wish) -> Option<(Cover, Option<ColorImage>)> {
    let path = folder.join(format!("{:016x}.img", hash(&wish.key)));
    if !path.exists() {
        let bytes = match &wish.source {
            CoverSource::Url(raw) => {
                let sep = if raw.contains('?') { '&' } else { '?' };
                let url = format!("{raw}{sep}param=640y640");
                let mut response = agent.get(&url).header("User-Agent", "tuns/0.1").call().ok()?;
                response.body_mut().with_config().limit(10 * 1024 * 1024).read_to_vec().ok()?
            }
            CoverSource::Local(audio_path) => crate::local::read_cover_bytes(audio_path)?,
        };
        if bytes.is_empty() {
            return None;
        }
        let _ = std::fs::write(&path, &bytes);
    }
    let bytes = std::fs::read(&path).ok()?;
    let image = image::load_from_memory(&bytes).ok()?.to_rgba8();
    let image = square(image);
    let big = wish.big.then(|| picture(&image, BIG.min(image.width()), FilterType::Triangle));
    Some((Cover::new(&image), big))
}

fn square(image: RgbaImage) -> RgbaImage {
    let (w, h) = image.dimensions();
    let side = w.min(h);
    if w == h { image } else { imageops::crop_imm(&image, (w - side) / 2, (h - side) / 2, side, side).to_image() }
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn picture(image: &RgbaImage, side: u32, filter: FilterType) -> ColorImage {
    let small = imageops::resize(image, side, side, filter);
    ColorImage::from_rgba_unmultiplied([side as usize; 2], small.as_raw())
}

/// 没有封面时，按名字画一幅小风景
fn drawing(key: &str) -> RgbaImage {
    let seed = hash(key);
    let pick = |shift: u32, range: u64| (seed >> shift) % range;
    let palette = MOODS[pick(0, 5) as usize].params.palette;
    let (sun_x, sun_y) = (6.0 + pick(8, 20) as f32, 6.0 + pick(16, 6) as f32);
    let (peak, height) = (8.0 + pick(24, 16) as f32, 10.0 + pick(32, 6) as f32);
    RgbaImage::from_fn(32, 32, |x, y| {
        let (px, py) = (x as f32, y as f32);
        let checker = (x + y) % 2 == 0;
        let level = if py > 22.0 {
            if (px - sun_x).abs() < 1.0 + (py - 22.0) * 0.4 && y % 2 == 0 { 5 } else if y % 3 == 0 { 2 } else { 1 }
        } else if py > 22.0 - (height - (px - peak).abs()).max(0.0) {
            if px < peak { 2 } else { 1 }
        } else if (px - sun_x).hypot(py - sun_y) < 4.3 {
            5
        } else {
            2 + (py / 9.0) as usize + (checker && y % 9 > 5) as usize
        };
        image::Rgba(palette[level.min(5)].map(|c| (c * 255.0) as u8))
    })
}

impl Cover {
    pub fn new(image: &RgbaImage) -> Self {
        let small = imageops::resize(image, PIXELS, PIXELS, FilterType::Triangle);
        // 每个颜色通道只留 6 档，用棋盘抖动过渡
        let pixel = RgbaImage::from_fn(PIXELS, PIXELS, |x, y| {
            let nudge = if (x + y) % 2 == 0 { 0.25 } else { -0.25 };
            let mut color = *small.get_pixel(x, y);
            for channel in &mut color.0[..3] {
                *channel = (((*channel as f32 / 51.0 + nudge).round().clamp(0.0, 5.0)) * 51.0) as u8;
            }
            color
        });
        let [w, h] = HAZE;
        let tiny = imageops::resize(image, w, h, FilterType::Triangle);
        let hazy = imageops::blur(&tiny, 5.5);
        Self {
            thumb: picture(image, THUMB, FilterType::Triangle),
            pixel: ColorImage::from_rgba_unmultiplied([PIXELS as usize; 2], pixel.as_raw()),
            look: Look::from_image(&small),
            haze: hazy.pixels().map(|p| [0, 1, 2].map(|i| p[i] as f32 / 255.0)).collect(),
        }
    }
}

/// Oklab 颜色空间：数值距离和人眼感受接近，适合挑颜色
#[derive(Clone, Copy, Debug)]
struct Lab {
    l: f32,
    a: f32,
    b: f32,
}

impl Lab {
    fn from_rgb(rgb: [f32; 3]) -> Self {
        let [r, g, b] = rgb.map(|c| if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) });
        let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
        let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
        let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
        Self {
            l: 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
            a: 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
            b: 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
        }
    }

    fn to_rgb(self) -> [f32; 3] {
        let l = (self.l + 0.396_337_78 * self.a + 0.215_803_76 * self.b).powi(3);
        let m = (self.l - 0.105_561_346 * self.a - 0.063_854_17 * self.b).powi(3);
        let s = (self.l - 0.089_484_18 * self.a - 1.291_485_5 * self.b).powi(3);
        [
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        ]
        .map(|c| if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.max(0.0).powf(1.0 / 2.4) - 0.055 })
    }

    fn chroma(self) -> f32 {
        self.a.hypot(self.b)
    }

    /// 限制鲜艳程度；屏幕显示不出来的颜色再继续降
    fn paint(self, most: f32) -> [f32; 4] {
        let mut scale = if self.chroma() > most { most / self.chroma() } else { 1.0 };
        loop {
            let rgb = Lab { l: self.l, a: self.a * scale, b: self.b * scale }.to_rgb();
            if scale < 0.02 || rgb.iter().all(|c| (-0.002..=1.002).contains(c)) {
                let [r, g, b] = rgb.map(|c| c.clamp(0.0, 1.0));
                return [r, g, b, 1.0];
            }
            scale *= 0.92;
        }
    }
}

impl Look {
    fn from_image(image: &RgbaImage) -> Self {
        let colors: Vec<Lab> = image.pixels().map(|p| Lab::from_rgb([0, 1, 2].map(|i| p[i] as f32 / 255.0))).collect();
        let groups = cluster(&colors);
        let count = colors.len() as f32;
        let light = colors.iter().map(|c| c.l).sum::<f32>() / count;
        // 看较鲜艳的那四分之一，而不是平均值：五彩的封面平均起来是灰的
        let mut chromas: Vec<f32> = colors.iter().map(|c| c.chroma()).collect();
        chromas.sort_by(f32::total_cmp);
        let vivid = chromas[chromas.len() * 3 / 4];

        // 最有代表性的颜色：占地大，又比较鲜艳
        let weight = |(color, share): &(Lab, f32)| share.sqrt() * (color.chroma() + 0.01).powf(1.4);
        let main = groups.iter().max_by(|x, y| weight(x).total_cmp(&weight(y))).expect("至少有一组").0;

        // 淡彩的封面提一点鲜艳度；真正的黑白封面保持黑白
        let boost = if vivid > 0.03 { (0.08 / main.chroma()).clamp(1.15, 2.0) } else { 1.0 };

        // 从暗到亮排 6 档，每一档用封面里明暗相近的颜色来上色
        const LEVELS: [(f32, f32); 6] = [(0.24, 0.06), (0.37, 0.10), (0.51, 0.14), (0.66, 0.14), (0.81, 0.10), (0.95, 0.045)];
        let palette = LEVELS.map(|(l, most)| {
            let near = |g: &(Lab, f32)| weight(g) * (-((l - g.0.l) / 0.2).powi(2)).exp() + weight(g) * 0.02;
            let best = groups.iter().max_by(|x, y| near(x).total_cmp(&near(y))).expect("至少有一组").0;
            // 色相取两者之间，鲜艳度单独算；直接相加的话，相反的颜色会抵消成灰色
            let blend = |x: f32, y: f32| x * 0.65 + y * 0.35;
            let mixed = Lab { l, a: blend(best.a, main.a), b: blend(best.b, main.b) };
            let scale = blend(best.chroma(), main.chroma()) * boost / mixed.chroma().max(0.001);
            Lab { l, a: mixed.a * scale, b: mixed.b * scale }.paint(most)
        });

        let dark = light < 0.40;
        let tone = |l: f32, most: f32| Lab { l, ..main }.paint(most);
        let (panel, ink) = if dark { (tone(0.24, 0.045), tone(0.93, 0.025)) } else { (tone(0.955, 0.018), tone(0.28, 0.045)) };

        let hue = main.b.atan2(main.a).to_degrees();
        let mood = match () {
            _ if dark => 4,                                    // 暗色封面：夜晚
            _ if vivid < 0.03 => 2,                            // 灰调：雨天
            _ if !(-40.0..110.0).contains(&hue) => 1,          // 蓝绿：正午
            _ if light > 0.68 => 0,                            // 明亮暖色：清晨
            _ => 3,                                            // 浓郁暖色：日落
        };
        Self { palette, panel, ink, mood }
    }
}

/// 把颜色分成几组（k-means），返回每组的中心和所占比例
fn cluster(colors: &[Lab]) -> Vec<(Lab, f32)> {
    let mut sorted = colors.to_vec();
    sorted.sort_by(|x, y| x.l.total_cmp(&y.l));
    let mut centers: Vec<Lab> = (0..6).map(|i| sorted[(i * 2 + 1) * sorted.len() / 12]).collect();
    let mut groups = Vec::new();
    for _ in 0..8 {
        let mut sums = vec![(Lab { l: 0.0, a: 0.0, b: 0.0 }, 0.0); centers.len()];
        for color in colors {
            let distance = |c: &Lab| (c.l - color.l).powi(2) + 4.0 * ((c.a - color.a).powi(2) + (c.b - color.b).powi(2));
            let nearest = (0..centers.len()).min_by(|&i, &j| distance(&centers[i]).total_cmp(&distance(&centers[j]))).expect("有 6 组");
            let (sum, count) = &mut sums[nearest];
            *sum = Lab { l: sum.l + color.l, a: sum.a + color.a, b: sum.b + color.b };
            *count += 1.0;
        }
        groups = sums.into_iter().filter(|(_, n)| *n > 0.0).map(|(s, n)| (Lab { l: s.l / n, a: s.a / n, b: s.b / n }, n / colors.len() as f32)).collect();
        centers = groups.iter().map(|(center, _)| *center).collect();
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(color: [u8; 3]) -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| {
            let shade = (x + y) as f32 / 128.0 * 0.5 + 0.6;
            let [r, g, b] = color.map(|c| (c as f32 * shade).min(255.0) as u8);
            image::Rgba([r, g, b, 255])
        })
    }

    fn lightness(color: [f32; 4]) -> f32 {
        Lab::from_rgb([color[0], color[1], color[2]]).l
    }

    /// 不管封面什么颜色，配色都必须从暗到亮，文字也必须看得清
    #[test]
    fn every_cover_gives_a_usable_palette() {
        let covers = [[255, 60, 40], [20, 20, 24], [250, 250, 250], [0, 0, 0], [40, 90, 220], [128, 128, 128], [255, 255, 0], [0, 255, 80]];
        for color in covers {
            let look = Cover::new(&flat(color)).look;
            let levels = look.palette.map(lightness);
            assert!(levels.windows(2).all(|w| w[1] > w[0] + 0.05), "{color:?} {levels:?}");
            assert!((lightness(look.panel) - lightness(look.ink)).abs() > 0.55, "{color:?}");
        }
    }

    #[test]
    fn scene_follows_the_cover() {
        assert_eq!(Cover::new(&flat([18, 20, 40])).look.mood, 4);
        assert_eq!(Cover::new(&flat([70, 140, 230])).look.mood, 1);
        assert_eq!(Cover::new(&flat([215, 80, 40])).look.mood, 3);
        assert_eq!(Cover::new(&flat([170, 170, 172])).look.mood, 2);
    }

    /// 五彩的浅色封面平均起来接近灰色，但不该被当成灰调
    #[test]
    fn colorful_covers_do_not_turn_gray() {
        let colors = [[235, 170, 190], [160, 215, 180], [175, 185, 235], [235, 215, 160]];
        let patches = RgbaImage::from_fn(64, 64, |x, y| {
            let [r, g, b] = colors[((x / 16 + y / 16 * 3) % 4) as usize];
            image::Rgba([r, g, b, 255])
        });
        let look = Cover::new(&patches).look;
        assert_ne!(look.mood, 2);
        let [r, g, b, _] = look.palette[2];
        assert!(Lab::from_rgb([r, g, b]).chroma() > 0.05);
    }

    #[test]
    fn color_conversion_round_trips() {
        for color in [[0.2, 0.5, 0.9], [1.0, 0.0, 0.0], [0.0, 0.0, 0.0], [1.0, 1.0, 1.0]] {
            let back = Lab::from_rgb(color).to_rgb();
            assert!(color.iter().zip(back).all(|(x, y)| (x - y).abs() < 0.01), "{color:?} {back:?}");
        }
    }

    #[test]
    fn playlist_cover_is_made_of_album_covers() {
        let library = Library::demo();
        let covers = Covers::new(false);
        let (key, cover) = covers.collage(&library, &library.playlists[0].songs).unwrap();
        assert!(key.starts_with("歌单:"));
        assert_eq!(cover.thumb.resolution(), [320, 320]);
        let first = covers.song(&library, library.playlists[0].songs[0]).unwrap();
        assert_eq!(cover.thumb[(3, 3)], first.thumb[(3, 3)]);
    }
}
