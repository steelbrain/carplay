//! Fonts for text the embedded ones cannot show: names in Japanese or Chinese beyond the
//! characters of those catalogs (the embedded Noto Sans CJK is cut down to them), Korean,
//! Hebrew, Arabic, Thai, Devanagari and other scripts, taken from the fonts installed on the
//! system (Noto on most Linux distributions and on Android), never bundled.
//!
//! Nothing is read until text on screen has a character the embedded fonts lack: egui asks
//! [`SystemFonts`] then, once per character and family, and the font it finds joins that
//! family's fallback chain after them (the semibold family gets the regular weight). A font
//! read once is kept and handed out again to the other families and to a new egui context
//! (Android starts one per GL surface). Latin names cost neither memory nor start-up time.
//! The first such name holds up one frame while the font directories are listed and the
//! font file read (a CJK collection is about 20 MB, kept in memory from then on).
//!
//! Outline fonts only: egui is built without colour glyphs, so colour emoji fonts (Noto
//! Color Emoji's bitmaps, `COLR` layers, Apple's `sbix`) are passed over for a monochrome
//! one (Noto Emoji, Symbola); without one, emoji stay boxes. Right-to-left text gets no
//! bidi reordering: egui shapes each run of one font on its own, so a Hebrew or Arabic word
//! reads right to left (Arabic letters joined), but the spaces between words come from Plex,
//! so the words of a name with several stay in stored order from left to right, the
//! reverse of how they are read.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use egui::epaint::text::{
    FallbackRequest, FontData, FontInsert, FontPriority, FontProvider, InsertFontFamily,
};
use skrifa::raw::FileRef;
use skrifa::{FontRef, MetadataProvider as _, Tag};

/// How deep the font directories are searched.
const MAX_DEPTH: u32 = 6;
/// At most this many font files are considered (a system with every font package).
const MAX_FILES: usize = 20_000;

/// The fonts installed in some directories, as a fallback for characters IBM Plex Sans
/// lacks (see the [module](self)). Give it to [`HomeUi::set_system_fonts`](crate::HomeUi::set_system_fonts).
#[derive(Debug)]
pub struct SystemFonts {
    dirs: Vec<PathBuf>,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// The font files under `dirs`, listed on the first request.
    files: Option<Vec<PathBuf>>,
    /// The faces read so far, by file, kept for the other families and new contexts.
    read: HashMap<PathBuf, FontData>,
    /// Files of no use: unreadable, or colour glyphs only.
    unusable: HashSet<PathBuf>,
    /// Characters no file has: not looked for again.
    missing: HashSet<char>,
}

impl SystemFonts {
    /// The fonts in `dirs` and their subdirectories.
    pub fn in_dirs(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs,
            state: Mutex::new(State::default()),
        }
    }

    /// The fonts of a Linux system, where fontconfig looks by default: `/usr/share/fonts`,
    /// `/usr/local/share/fonts`, and the user's (`$XDG_DATA_HOME/fonts`, `~/.fonts`).
    pub fn linux() -> Self {
        let mut dirs = vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
        ];
        let home = std::env::var_os("HOME").map(PathBuf::from);
        match std::env::var_os("XDG_DATA_HOME") {
            Some(data) if !data.is_empty() => dirs.push(PathBuf::from(data).join("fonts")),
            _ => dirs.extend(home.iter().map(|home| home.join(".local/share/fonts"))),
        }
        dirs.extend(home.iter().map(|home| home.join(".fonts")));
        Self::in_dirs(dirs)
    }

    /// Android's own fonts, in `/system/fonts`.
    pub fn android() -> Self {
        Self::in_dirs(vec![PathBuf::from("/system/fonts")])
    }

    /// Whether the directories have been listed: only once text needed a font.
    #[cfg(test)]
    pub(crate) fn listed(&self) -> bool {
        self.lock().files.is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl FontProvider for SystemFonts {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let c = request.cluster.chars().next()?;
        let mut state = self.lock();
        if state.missing.contains(&c) {
            return None;
        }
        let State {
            files,
            read,
            unusable,
            ..
        } = &mut *state;
        let files = files.get_or_insert_with(|| find_files(&self.dirs));
        let mut found = None;
        for path in candidates(files, c) {
            if unusable.contains(path) {
                continue;
            }
            if let Some(font) = read.get(path) {
                if font_draws(font, c) {
                    found = Some((path.clone(), font.clone()));
                    break;
                }
                continue;
            }
            let Ok(data) = std::fs::read(path) else {
                unusable.insert(path.clone());
                continue;
            };
            match face_with(&data, c) {
                Face::Has(index) => {
                    tracing::info!(
                        "home screen: {} for {c:?} (U+{:04X}) and its script",
                        path.display(),
                        u32::from(c)
                    );
                    let mut font = FontData::from_owned(data);
                    font.index = index;
                    read.insert(path.clone(), font.clone());
                    found = Some((path.clone(), font));
                    break;
                }
                Face::Unusable => {
                    unusable.insert(path.clone());
                }
                Face::Lacks => {}
            }
        }
        let Some((path, font)) = found else {
            state.missing.insert(c);
            return None;
        };
        // The same name for every family and context: egui parses a face once per context.
        let name = format!("system:{}#{}", path.display(), font.index);
        let family = InsertFontFamily {
            family: request.family.clone(),
            priority: FontPriority::Lowest,
        };
        Some(FontInsert::new(&name, font, vec![family]))
    }
}

/// Whether a face read before draws `c`.
fn font_draws(font: &FontData, c: char) -> bool {
    let data: &[u8] = (*font.font).as_ref();
    FontRef::from_index(data, font.index).is_ok_and(|face| {
        face.charmap()
            .map(c)
            .is_some_and(|glyph| glyph.to_u32() != 0)
    })
}

/// The font files (TrueType, OpenType and collections of them) in `dirs` and below.
fn find_files(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<(PathBuf, u32)> = dirs.iter().rev().map(|d| (d.clone(), 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        // A link back up the tree is followed once.
        let Ok(real) = dir.canonicalize() else {
            continue;
        };
        if !seen.insert(real) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Links followed: distributions link font directories into place.
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if is_font_file(&path) && found.len() < MAX_FILES {
                found.push(path);
            }
        }
    }
    found
}

fn is_font_file(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["ttf", "otf", "ttc", "otc"]
            .iter()
            .any(|f| e.eq_ignore_ascii_case(f))
    })
}

/// Starts of font file names likely to have `c`, best first: Noto's font for its script
/// (as Linux distributions and Android name them), other common ones, a serif last.
fn stems(c: char) -> &'static [&'static str] {
    const CJK: &[&str] = &[
        "NotoSansCJK",
        "NotoSansJP",
        "NotoSansSC",
        "NotoSansTC",
        "NotoSansKR",
        "NotoSansHK",
        "SourceHanSans",
        "DroidSansFallback",
        "wqy-microhei",
        "wqy-zenhei",
        "NanumGothic",
        "NotoSerifCJK",
    ];
    const EMOJI: &[&str] = &[
        "NotoEmoji",
        "Symbola",
        "OpenMoji-black",
        "NotoSansSymbols2",
        "NotoSansSymbols",
        "DejaVuSans",
    ];
    const SYMBOLS: &[&str] = &[
        "NotoSansSymbols2",
        "NotoSansSymbols",
        "NotoSansMath",
        "DejaVuSans",
        "FreeSerif",
        "Symbola",
    ];
    const OTHER: &[&str] = &["NotoSans-", "NotoSans[", "DejaVuSans", "FreeSans"];
    match u32::from(c) {
        0x0530..=0x058F => &["NotoSansArmenian", "NotoSerifArmenian", "DejaVuSans"],
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => &[
            "NotoSansHebrew",
            "NotoSerifHebrew",
            "DejaVuSans",
            "FreeSans",
        ],
        0x0600..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            &[
                "NotoSansArabic",
                "NotoNaskhArabic",
                "NotoKufiArabic",
                "DejaVuSans",
                "FreeSerif",
            ]
        }
        0x0900..=0x097F | 0xA8E0..=0xA8FF => &[
            "NotoSansDevanagari",
            "NotoSerifDevanagari",
            "Lohit-Devanagari",
            "FreeSans",
        ],
        0x0980..=0x09FF => &["NotoSansBengali", "NotoSerifBengali", "Lohit-Bengali"],
        0x0A00..=0x0A7F => &["NotoSansGurmukhi", "NotoSerifGurmukhi", "Lohit-Gurmukhi"],
        0x0A80..=0x0AFF => &["NotoSansGujarati", "NotoSerifGujarati", "Lohit-Gujarati"],
        0x0B00..=0x0B7F => &["NotoSansOriya", "NotoSerifOriya", "Lohit-Odia"],
        0x0B80..=0x0BFF => &["NotoSansTamil", "NotoSerifTamil", "Lohit-Tamil"],
        0x0C00..=0x0C7F => &["NotoSansTelugu", "NotoSerifTelugu", "Lohit-Telugu"],
        0x0C80..=0x0CFF => &["NotoSansKannada", "NotoSerifKannada", "Lohit-Kannada"],
        0x0D00..=0x0D7F => &["NotoSansMalayalam", "NotoSerifMalayalam", "Lohit-Malayalam"],
        0x0D80..=0x0DFF => &["NotoSansSinhala", "NotoSerifSinhala"],
        0x0E00..=0x0E7F => &["NotoSansThai", "NotoSerifThai", "Loma", "Garuda"],
        0x0E80..=0x0EFF => &["NotoSansLao", "NotoSerifLao"],
        0x1000..=0x109F => &["NotoSansMyanmar", "NotoSerifMyanmar"],
        0x10A0..=0x10FF | 0x2D00..=0x2D2F => {
            &["NotoSansGeorgian", "NotoSerifGeorgian", "DejaVuSans"]
        }
        0x1200..=0x139F => &["NotoSansEthiopic", "NotoSerifEthiopic"],
        0x1780..=0x17FF => &["NotoSansKhmer", "NotoSerifKhmer"],
        0x1100..=0x11FF
        | 0x2E80..=0x2FDF
        | 0x2FF0..=0x31FF
        | 0x3200..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7FF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF
        | 0x2_0000..=0x3_FFFF => CJK,
        0x2300..=0x23FF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x1_F000..=0x1_FAFF => EMOJI,
        0x2000..=0x2BFF => SYMBOLS,
        _ => OTHER,
    }
}

/// The font files most likely to have `c`, best first: those whose name starts with one of
/// its [`stems`], regular ones (any width, any variable weight) before bold, light, italic
/// or monospaced ones, then in the stems' order, a "UI" face (made for the line height of
/// interface text) before others, and shorter names first.
fn candidates(files: &[PathBuf], c: char) -> Vec<&PathBuf> {
    let stems = stems(c);
    let mut ranked: Vec<_> = files
        .iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?;
            let (index, rest) = stems.iter().enumerate().find_map(|(index, stem)| {
                let head = name.get(..stem.len())?;
                head.eq_ignore_ascii_case(stem)
                    .then(|| (index, name.get(stem.len()..).unwrap_or("")))
            })?;
            let rest = rest.to_ascii_lowercase();
            let other_style = [
                "bold", "black", "heavy", "medium", "light", "thin", "italic", "oblique", "mono",
            ]
            .iter()
            .any(|style| rest.contains(style));
            let ui = rest.starts_with("ui");
            Some(((other_style, index, !ui, name.len()), path))
        })
        .collect();
    ranked.sort();
    ranked.into_iter().map(|(_, path)| path).collect()
}

/// What a font file offers for one character.
#[derive(Debug, PartialEq, Eq)]
enum Face {
    /// The face at this index in the file draws it.
    Has(u32),
    /// No face has it; the file may serve other characters.
    Lacks,
    /// Not a font egui can draw: unreadable, or colour glyphs only.
    Unusable,
}

/// Which face of a font file (`data`: one font, or a collection) draws `c` as an outline.
fn face_with(data: &[u8], c: char) -> Face {
    let Ok(file) = FileRef::new(data) else {
        return Face::Unusable;
    };
    let mut usable = false;
    for (index, font) in (0u32..).zip(file.fonts()) {
        let Ok(font) = font else {
            continue;
        };
        if !draws_outlines(|tag| font_has(&font, tag)) {
            continue;
        }
        usable = true;
        if font
            .charmap()
            .map(c)
            .is_some_and(|glyph| glyph.to_u32() != 0)
        {
            return Face::Has(index);
        }
    }
    if usable { Face::Lacks } else { Face::Unusable }
}

fn font_has(font: &FontRef<'_>, tag: [u8; 4]) -> bool {
    font.table_data(Tag::new(&tag)).is_some()
}

/// Whether a face with these tables (`has` says which) draws outlines that egui shows: it
/// has outlines (`glyf`, `CFF ` or `CFF2`) and is no colour font, whose outlines are empty
/// or stand-ins (`CBDT` and `sbix` bitmaps, `COLR` layers).
fn draws_outlines(has: impl Fn([u8; 4]) -> bool) -> bool {
    (has(*b"glyf") || has(*b"CFF ") || has(*b"CFF2"))
        && !(has(*b"CBDT") || has(*b"sbix") || has(*b"COLR"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Font files as Debian, Arch, Fedora and Android name and place them.
    fn installed() -> Vec<PathBuf> {
        [
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansMonoCJKjp-Regular.otf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansHebrew-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSerifHebrew-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansArabicUI-Regular.ttf",
            "/usr/share/fonts/noto/NotoSansThai-Regular.ttf",
            "/usr/share/fonts/google-noto-vf/NotoSansDevanagari[wdth,wght].ttf",
            "/usr/share/fonts/noto/NotoColorEmoji.ttf",
            "/system/fonts/NotoSansThaiUI-Regular.ttf",
            "/system/fonts/NotoNaskhArabic-Regular.ttf",
            "/system/fonts/NotoEmoji-Regular.ttf",
            "/system/fonts/Roboto-Regular.ttf",
            "/system/fonts/fonts.xml",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }

    fn names(files: Vec<&PathBuf>) -> Vec<&str> {
        files
            .into_iter()
            .filter_map(|p| p.file_name()?.to_str())
            .collect()
    }

    #[test]
    fn each_script_goes_to_the_fonts_made_for_it() {
        let files = installed();
        // Japanese, Chinese and Korean: the regular sans CJK collection, then its serif.
        for c in ['あ', '日', '中', '한'] {
            assert_eq!(
                names(candidates(&files, c)),
                [
                    "NotoSansCJK-Regular.ttc",
                    "NotoSerifCJK-Regular.ttc",
                    "NotoSansCJK-Bold.ttc"
                ],
                "{c}"
            );
        }
        assert_eq!(
            names(candidates(&files, 'א')),
            [
                "NotoSansHebrew-Regular.ttf",
                "NotoSerifHebrew-Regular.ttf",
                "DejaVuSans.ttf",
                "NotoSansHebrew-Bold.ttf",
                "DejaVuSansMono.ttf",
                "DejaVuSans-Bold.ttf",
            ]
        );
        // A "UI" face first.
        assert_eq!(
            names(candidates(&files, 'ع'))[..3],
            [
                "NotoSansArabicUI-Regular.ttf",
                "NotoSansArabic-Regular.ttf",
                "NotoNaskhArabic-Regular.ttf"
            ]
        );
        assert_eq!(
            names(candidates(&files, 'ไ')),
            ["NotoSansThaiUI-Regular.ttf", "NotoSansThai-Regular.ttf"]
        );
        // A variable font is as good as a regular one.
        assert_eq!(
            names(candidates(&files, 'न')),
            ["NotoSansDevanagari[wdth,wght].ttf"]
        );
        // Monochrome emoji only: the colour font is not even read.
        assert_eq!(
            names(candidates(&files, '😀'))[..2],
            ["NotoEmoji-Regular.ttf", "DejaVuSans.ttf"]
        );
        // Anything else: Noto Sans, then DejaVu.
        assert_eq!(
            names(candidates(&files, 'ʬ'))[..2],
            ["NotoSans-Regular.ttf", "DejaVuSans.ttf"]
        );
        assert_eq!(candidates(&[], 'あ').len(), 0);
    }

    #[test]
    fn a_face_is_taken_only_for_characters_it_draws() {
        fn with(tags: &[[u8; 4]]) -> impl Fn([u8; 4]) -> bool + '_ {
            move |tag| tags.contains(&tag)
        }
        let plex: &[u8] = include_bytes!("../assets/IBMPlexSans-Regular.ttf");
        assert_eq!(face_with(plex, 'a'), Face::Has(0));
        assert_eq!(face_with(plex, 'あ'), Face::Lacks);
        assert_eq!(face_with(b"not a font", 'a'), Face::Unusable);
        // Colour fonts draw nothing here: bitmaps (Noto Color Emoji), sbix, COLR layers.
        assert!(draws_outlines(with(&[*b"cmap", *b"glyf"])));
        assert!(draws_outlines(with(&[*b"cmap", *b"CFF "])));
        assert!(draws_outlines(with(&[*b"cmap", *b"CFF2"])));
        assert!(!draws_outlines(with(&[*b"cmap", *b"CBDT", *b"CBLC"])));
        assert!(!draws_outlines(with(&[*b"cmap", *b"glyf", *b"sbix"])));
        assert!(!draws_outlines(with(&[
            *b"cmap", *b"glyf", *b"COLR", *b"CPAL"
        ])));
    }

    #[test]
    fn the_font_found_serves_every_family_and_context_and_misses_are_remembered() {
        use egui::FontFamily;

        use crate::theme::semibold;

        let dir = std::env::temp_dir().join(format!("carplay-ui-fonts-{}", std::process::id()));
        let nested = dir.join("truetype/noto");
        std::fs::create_dir_all(&nested).unwrap();
        // Plex standing in for Noto Sans, the font for characters of no listed script: it has
        // 'a', asked for here as egui would ask for a character Plex lacks.
        let noto_sans = nested.join("NotoSans-Regular.ttf");
        std::fs::write(
            &noto_sans,
            include_bytes!("../assets/IBMPlexSans-Regular.ttf"),
        )
        .unwrap();
        std::fs::write(nested.join("NotoSansHebrew-Regular.ttf"), b"not a font").unwrap();
        let fonts = SystemFonts::in_dirs(vec![dir.clone(), dir.join("absent")]);
        assert!(!fonts.listed());
        let ask = |cluster: &str, family: &FontFamily| {
            fonts.font_for(&FallbackRequest { cluster, family })
        };
        let insert = ask("a", &FontFamily::Proportional).expect("a font");
        assert!(fonts.listed());
        assert!(
            insert.name.ends_with("NotoSans-Regular.ttf#0"),
            "{}",
            insert.name
        );
        assert_eq!(insert.data.index, 0);
        let families: Vec<_> = insert.families.iter().map(|f| f.family.clone()).collect();
        assert_eq!(families, [FontFamily::Proportional]);
        // egui asks each family, and a new context (a new Android surface) asks again: the
        // face read before answers, under the same name, without reading the file again.
        std::fs::remove_file(&noto_sans).unwrap();
        for (cluster, family) in [("a", semibold()), ("b", FontFamily::Proportional)] {
            let again = ask(cluster, &family).expect("the font read before");
            assert_eq!(again.name, insert.name);
            assert!(std::sync::Arc::ptr_eq(&again.data.font, &insert.data.font));
            let families: Vec<_> = again.families.iter().map(|f| f.family.clone()).collect();
            assert_eq!(families, [family]);
        }
        // Hebrew: the only candidate is no font; quietly none, and not looked for again.
        assert!(ask("א", &FontFamily::Proportional).is_none());
        assert!(fonts.lock().missing.contains(&'א'));
        assert_eq!(fonts.lock().unusable.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
