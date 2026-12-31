use std::sync::OnceLock;

use regex::Regex;

use crate::db::TorrentFile;
use crate::taxonomy;

/// Classification result ensuring CSAM/abuse and custom-blocked torrents are never persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassifyOutcome {
    Category(u32),
    Blocked,
}

const BANNED_SUBSTRINGS: &[&str] = &[
    "csam",
    "csae",
    "pthc",
    "pytc",
    "hussyfan",
    "toddlercon",
    "kiddyporn",
    "kiddieporn",
    "kiddie porn",
    "kiddy porn",
    "childporn",
    "child porn",
    "child sex",
    "child abuse",
    "child sexual",
    "preteen porn",
    "preteen sex",
    "preteen nude",
    "underage porn",
    "underage sex",
    "underage nude",
    "minor porn",
    "minor sex",
    "pedophile",
    "pedophilia",
    "pedo porn",
    "paedophile",
    "paedophilia",
    "lolicon",
    "loli porn",
    "shotacon",
    "shota porn",
    "jailbait",
    "hurtcore",
    "zoophilia",
    "bestiality",
    "crush porn",
    "snuff film",
    "revenge porn",
    "rape porn",
];

struct Patterns {
    banned_age_sexual: Regex,
    banned_word_tokens: Regex,
    tv_episode: Regex,
    tv_season: Regex,
    tv_daily: Regex,
    xxx: Regex,
    anime: Regex,
    documentary: Regex,
    sport: Regex,
    game_scene: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        banned_age_sexual: Regex::new(
            r"(?i)\b(?:(?:[5-9]|1[0-5])\s*(?:yo|yr|yrs|y[\s.]*o\.?|year\s+old).{0,24}(?:sex|porn|nude|xxx|naked|nsfw)|(?:sex|porn|nude|xxx|naked|nsfw).{0,24}(?:[5-9]|1[0-5])\s*(?:yo|yr|yrs|y[\s.]*o\.?|year\s+old)|teen(?:1[0-5])(?:sex|porn|nude|xxx))\b",
        )
        .expect("valid age-safety regex"),
        banned_word_tokens: Regex::new(r"(?i)\b(?:csam|csae|pthc|pytc|pedo|paedo)\b")
            .expect("valid banned token regex"),
        tv_episode: Regex::new(r"(?i)(?:^|[\s._\-\[])(?:s\d{1,2}\s*e\d{1,3}|\d{1,2}x\d{2}|ep\.?\s*\d{1,3})(?:$|[\s._\-\]])")
            .expect("valid tv episode regex"),
        tv_season: Regex::new(r"(?i)\b(?:season\s*\d{1,2}|s\d{1,2}\s*(?:complete|pack)|complete\s*series)\b")
            .expect("valid tv season regex"),
        tv_daily: Regex::new(r"(?i)\b20\d{2}[\s._\-]\d{2}[\s._\-]\d{2}\b")
            .expect("valid tv daily regex"),
        xxx: Regex::new(r"(?i)\b(?:xxx|porn|porno|brazzers|bangbros|naughtyamerica|realitykings|mofos|blacked|tushy|vixen|jav|onlyfans|hentai|nsfw|fetish|playboy|penthouse|adult[\s._\-]video|sex[\s._\-]tape|cumshot|blowjob|hardcore)\b")
            .expect("valid xxx regex"),
        anime: Regex::new(r"(?i)\b(?:anime|subsplease|erai[\s._\-]raws|horriblesubs|dual[\s._\-]audio|crunchyroll)\b")
            .expect("valid anime regex"),
        documentary: Regex::new(r"(?i)\b(?:documentary|docu|natgeo|national[\s._\-]geographic|bbc[\s._\-]horizon|frontline|nova)\b")
            .expect("valid documentary regex"),
        sport: Regex::new(r"(?i)\b(?:ufc|wwe|aew|nba|nfl|nhl|mlb|motogp|formula[\s._\-]?1|f1|premier[\s._\-]league|uefa|champions[\s._\-]league)\b")
            .expect("valid sport regex"),
        game_scene: Regex::new(r"(?i)\b(?:fitgirl|dodi|codex|skidrow|plaza|rune|elamigos|tenoke|empress|repack|gog|steamrip)\b")
            .expect("valid game regex"),
    })
}

/// Parse comma- or newline-separated custom banned keywords from `app_settings`.
pub fn parse_custom_banned_keywords(raw: &str) -> Vec<String> {
    raw.split([',', '\n', '\r'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Classify a torrent into a Torznab category ID, or return `Blocked` on safety policy match.
pub fn classify_torrent(
    name: &str,
    files: &[TorrentFile],
    custom_banned_keywords: &[String],
) -> ClassifyOutcome {
    if is_blocked(name, files, custom_banned_keywords) {
        return ClassifyOutcome::Blocked;
    }

    let name_lower = name.to_ascii_lowercase();
    let weights = ExtensionWeights::from_files(name, files);
    let pat = patterns();

    if pat.xxx.is_match(&name_lower) {
        return ClassifyOutcome::Category(classify_xxx(&name_lower, &weights));
    }

    if weights.audiobook > 0 && weights.audiobook >= weights.video / 4 {
        return ClassifyOutcome::Category(3030);
    }

    let is_tv = pat.tv_episode.is_match(&name_lower)
        || pat.tv_season.is_match(&name_lower)
        || (pat.tv_daily.is_match(&name_lower) && weights.video > 0);
    if is_tv && weights.video >= weights.audio_total() && weights.video >= weights.books_total() {
        return ClassifyOutcome::Category(classify_tv(&name_lower, pat));
    }

    if weights.video > 0
        && weights.video >= weights.audio_total()
        && weights.video >= weights.books_total()
        && weights.video >= weights.console
        && weights.video >= weights.pc_exec
    {
        return ClassifyOutcome::Category(classify_movie(&name_lower));
    }

    if weights.audio_total() > 0 && weights.audio_total() >= weights.books_total() {
        if name_lower.contains("audiobook") {
            return ClassifyOutcome::Category(3030);
        }
        if weights.audio_lossless > weights.audio_mp3 {
            return ClassifyOutcome::Category(3040);
        }
        if weights.audio_mp3 > 0 {
            return ClassifyOutcome::Category(3010);
        }
        return ClassifyOutcome::Category(3000);
    }

    if weights.books_total() > 0 {
        return ClassifyOutcome::Category(classify_books(&name_lower, &weights));
    }

    if (weights.console > 0 || has_console_hint(&name_lower))
        && (weights.console > 0 || weights.iso > 0)
    {
        return ClassifyOutcome::Category(classify_console(&name_lower));
    }

    if weights.android > 0 {
        return ClassifyOutcome::Category(4070);
    }
    if weights.ios > 0 {
        return ClassifyOutcome::Category(4060);
    }
    if (weights.mac > 0 || contains_any(&name_lower, &["macos", "osx", "mac os"]))
        && (weights.mac > 0 || weights.pc_exec > 0 || weights.archive > 0)
    {
        return ClassifyOutcome::Category(4030);
    }
    if weights.pc_exec > 0 || weights.iso > 0 || weights.archive > 0 {
        if pat.game_scene.is_match(&name_lower) {
            return ClassifyOutcome::Category(4050);
        }
        if weights.iso > 0 {
            return ClassifyOutcome::Category(4020);
        }
        return ClassifyOutcome::Category(4010);
    }
    if pat.game_scene.is_match(&name_lower) {
        return ClassifyOutcome::Category(4050);
    }

    if weights.video == 0 && (is_tv || has_video_quality_hint(&name_lower)) {
        return ClassifyOutcome::Category(if is_tv {
            classify_tv(&name_lower, pat)
        } else {
            classify_movie(&name_lower)
        });
    }

    ClassifyOutcome::Category(taxonomy::other_id())
}

fn is_blocked(name: &str, files: &[TorrentFile], custom_banned_keywords: &[String]) -> bool {
    let normalized_custom: Vec<(String, String)> = custom_banned_keywords
        .iter()
        .filter_map(|kw| {
            let trimmed = kw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let kw_lower = trimmed.to_ascii_lowercase();
            let kw_norm = normalize_for_safety(&kw_lower);
            Some((kw_lower, kw_norm))
        })
        .collect();
    let pat = patterns();

    let check_text = |text: &str| -> bool {
        let lower = text.to_ascii_lowercase();
        let normalized = normalize_for_safety(&lower);
        if BANNED_SUBSTRINGS
            .iter()
            .any(|term| normalized.contains(term) || lower.contains(term))
        {
            return true;
        }
        if pat.banned_word_tokens.is_match(&normalized)
            || pat.banned_age_sexual.is_match(&normalized)
            || pat.banned_age_sexual.is_match(&lower)
        {
            return true;
        }
        normalized_custom.iter().any(|(kw_lower, kw_norm)| {
            lower.contains(kw_lower) || (!kw_norm.is_empty() && normalized.contains(kw_norm))
        })
    };

    if check_text(name) {
        return true;
    }
    files.iter().any(|f| check_text(&f.path))
}

fn normalize_for_safety(lower: &str) -> String {
    let mut out = String::with_capacity(lower.len());
    let mut prev_space = true;
    for ch in lower.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim_end().to_string()
}

fn classify_xxx(name: &str, weights: &ExtensionWeights) -> u32 {
    if weights.images > 0 && weights.video == 0 {
        6060
    } else if contains_any(name, &["2160p", "4k", "uhd"]) {
        6045
    } else if contains_any(name, &["web-dl", "webdl", "webrip"]) {
        6090
    } else if contains_any(name, &["dvd", "dvdr", "dvdrip"]) {
        6010
    } else if contains_any(name, &["wmv"]) {
        6020
    } else if contains_any(name, &["xvid"]) {
        6030
    } else if contains_any(name, &["1080p", "720p", "x264", "x265", "hevc"]) {
        6040
    } else if contains_any(name, &["480p", "sdtv"]) {
        6080
    } else if contains_any(name, &["pack", "collection", "megapack"]) {
        6050
    } else {
        6000
    }
}

fn classify_tv(name: &str, pat: &Patterns) -> u32 {
    if pat.anime.is_match(name) {
        5070
    } else if pat.documentary.is_match(name) {
        5080
    } else if pat.sport.is_match(name) {
        5060
    } else if contains_any(name, &["2160p", "4k", "uhd"]) {
        5045
    } else if contains_any(name, &["x265", "hevc", "h265", "h.265"]) {
        5090
    } else if contains_any(name, &["web-dl", "webdl", "webrip"]) {
        5010
    } else if contains_any(name, &["1080p", "720p", "hdtv", "x264"]) {
        5040
    } else if contains_any(name, &["480p", "sdtv", "xvid", "dvdrip"]) {
        5030
    } else {
        5000
    }
}

fn classify_movie(name: &str) -> u32 {
    if contains_any(name, &["2160p", "4k", "uhd"]) {
        2045
    } else if contains_any(
        name,
        &["bluray", "blu-ray", "bdremux", "remux", "bdrip", "brrip"],
    ) {
        2050
    } else if contains_any(name, &["3d", "hsbs", "h-sbs", "hou"]) {
        2060
    } else if contains_any(name, &["dvd", "dvdr", "dvdrip"]) {
        2070
    } else if contains_any(name, &["web-dl", "webdl", "webrip"]) {
        2080
    } else if contains_any(name, &["1080p", "720p", "hdrip"]) {
        2040
    } else if contains_any(name, &["480p", "xvid", "dvdscr", "hdcam", "camrip"]) {
        2030
    } else {
        2000
    }
}

fn classify_books(name: &str, weights: &ExtensionWeights) -> u32 {
    if weights.comics > 0 || contains_any(name, &["comic", "manga", "graphic novel"]) {
        7030
    } else if contains_any(name, &["magazine", "weekly", "monthly"]) && weights.pdf > 0 {
        7010
    } else if contains_any(
        name,
        &[
            "oreilly",
            "o'reilly",
            "manning",
            "packt",
            "wiley",
            "springer",
            "apress",
            "textbook",
            "handbook",
            "programming",
            "algorithm",
        ],
    ) {
        7040
    } else {
        7020
    }
}

fn classify_console(name: &str) -> u32 {
    if contains_any(name, &["ps4"]) {
        1180
    } else if contains_any(name, &["ps3"]) {
        1080
    } else if contains_any(name, &["vita", "psvita"]) {
        1120
    } else if contains_any(name, &["psp"]) {
        1020
    } else if contains_any(name, &["3ds"]) {
        1110
    } else if contains_any(name, &["nds"]) {
        1010
    } else if contains_any(name, &["wiiu", "wii u"]) {
        1130
    } else if contains_any(name, &["wii"]) {
        1030
    } else if contains_any(name, &["xbox one", "xbone", "xbox.one"]) {
        1140
    } else if contains_any(name, &["xbox 360", "xbox360", "x360"]) {
        1050
    } else if contains_any(name, &["xbox"]) {
        1040
    } else {
        1090
    }
}

fn has_console_hint(name: &str) -> bool {
    contains_any(
        name,
        &[
            "ps4", "ps3", "psvita", "vita", "psp", "3ds", "nds", "wiiu", "wii", "xbox", "x360",
            "switch", "nsp", "xci",
        ],
    )
}

fn has_video_quality_hint(name: &str) -> bool {
    contains_any(
        name,
        &[
            "2160p", "1080p", "720p", "bluray", "web-dl", "webrip", "bdrip", "dvdrip",
        ],
    )
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

#[derive(Default)]
struct ExtensionWeights {
    video: u64,
    audio_lossless: u64,
    audio_mp3: u64,
    audiobook: u64,
    ebook: u64,
    comics: u64,
    pdf: u64,
    pc_exec: u64,
    mac: u64,
    android: u64,
    ios: u64,
    iso: u64,
    archive: u64,
    console: u64,
    images: u64,
}

impl ExtensionWeights {
    fn audio_total(&self) -> u64 {
        self.audio_lossless
            .saturating_add(self.audio_mp3)
            .saturating_add(self.audiobook)
    }

    fn books_total(&self) -> u64 {
        self.ebook
            .saturating_add(self.comics)
            .saturating_add(self.pdf)
    }

    fn from_files(name: &str, files: &[TorrentFile]) -> Self {
        let mut w = Self::default();
        if files.is_empty() {
            w.add_path(name, 1);
            return w;
        }
        for file in files {
            w.add_path(&file.path, file.size.max(1));
        }
        w
    }

    fn add_path(&mut self, path: &str, size: u64) {
        let Some((_, ext)) = path.rsplit_once('.') else {
            return;
        };
        let ext = ext.trim();
        if ext.is_empty() || ext.len() > 8 {
            return;
        }
        let matches_any =
            |candidates: &[&str]| candidates.iter().any(|c| ext.eq_ignore_ascii_case(c));
        if matches_any(&[
            "mkv", "mp4", "avi", "mov", "wmv", "m4v", "mpg", "mpeg", "ts", "m2ts", "webm", "flv",
            "vob", "ogv",
        ]) {
            self.video = self.video.saturating_add(size);
        } else if matches_any(&["flac", "ape", "wv", "alac", "wav", "aiff", "dsf", "dff"]) {
            self.audio_lossless = self.audio_lossless.saturating_add(size);
        } else if matches_any(&["mp3", "aac", "ogg", "opus", "wma", "m4a"]) {
            self.audio_mp3 = self.audio_mp3.saturating_add(size);
        } else if matches_any(&["m4b", "aa", "aax"]) {
            self.audiobook = self.audiobook.saturating_add(size);
        } else if matches_any(&["epub", "mobi", "azw", "azw3", "fb2", "djvu", "lit"]) {
            self.ebook = self.ebook.saturating_add(size);
        } else if matches_any(&["cbr", "cbz", "cb7"]) {
            self.comics = self.comics.saturating_add(size);
        } else if ext.eq_ignore_ascii_case("pdf") {
            self.pdf = self.pdf.saturating_add(size);
        } else if matches_any(&["exe", "msi", "deb", "rpm", "appimage"]) {
            self.pc_exec = self.pc_exec.saturating_add(size);
        } else if matches_any(&["dmg", "pkg"]) {
            self.mac = self.mac.saturating_add(size);
        } else if ext.eq_ignore_ascii_case("apk") {
            self.android = self.android.saturating_add(size);
        } else if ext.eq_ignore_ascii_case("ipa") {
            self.ios = self.ios.saturating_add(size);
        } else if matches_any(&["iso", "img", "bin", "cue", "nrg", "mdf"]) {
            self.iso = self.iso.saturating_add(size);
        } else if matches_any(&["zip", "rar", "7z", "tar", "gz", "xz"]) {
            self.archive = self.archive.saturating_add(size);
        } else if matches_any(&[
            "nsp", "xci", "cia", "3ds", "nds", "wbfs", "gcz", "rvz", "pbp", "cso", "vpk",
        ]) {
            self.console = self.console.saturating_add(size);
        } else if matches_any(&["jpg", "jpeg", "png", "gif", "webp", "bmp", "tiff"]) {
            self.images = self.images.saturating_add(size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64) -> TorrentFile {
        TorrentFile {
            path: path.to_string(),
            size,
        }
    }

    #[test]
    fn classifies_across_major_torznab_categories() {
        assert_eq!(
            classify_torrent(
                "Example.Show.S01E02.1080p.WEB-DL.x264",
                &[file("show.mkv", 2_000_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(5010)
        );
        assert_eq!(
            classify_torrent(
                "Example.Show.S02E05.2160p.HEVC",
                &[file("show.mkv", 5_000_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(5045)
        );
        assert_eq!(
            classify_torrent(
                "Dune.2021.1080p.BluRay.x264",
                &[file("movie.mkv", 10_000_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(2050)
        );
        assert_eq!(
            classify_torrent(
                "Artist.Album.2024.FLAC",
                &[file("01.flac", 40_000_000), file("cover.jpg", 500_000)],
                &[]
            ),
            ClassifyOutcome::Category(3040)
        );
        assert_eq!(
            classify_torrent(
                "Novel.Audiobook.Unabridged",
                &[file("book.m4b", 300_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(3030)
        );
        assert_eq!(
            classify_torrent("Some.Book.EPUB", &[file("book.epub", 2_000_000)], &[]),
            ClassifyOutcome::Category(7020)
        );
        assert_eq!(
            classify_torrent(
                "Indie.Game.GOG.Repack",
                &[file("setup.exe", 1_500_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(4050)
        );
        assert_eq!(
            classify_torrent(
                "Studio.XXX.1080p.WEB-DL",
                &[file("clip.mp4", 1_200_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(6090)
        );
        assert_eq!(
            classify_torrent(
                "Adult.XXX.ImageSet",
                &[file("01.jpg", 2_000_000), file("02.jpg", 2_000_000)],
                &[]
            ),
            ClassifyOutcome::Category(6060)
        );
    }

    #[test]
    fn blocks_csam_abuse_and_custom_keywords_in_name_or_files() {
        assert_eq!(
            classify_torrent("bad.CSAM.archive", &[file("a.mp4", 5000)], &[]),
            ClassifyOutcome::Blocked
        );
        assert_eq!(
            classify_torrent("innocent-name", &[file("sub/pthc_clip.mkv", 5000)], &[]),
            ClassifyOutcome::Blocked
        );
        assert_eq!(
            classify_torrent(
                "Safe.Documentary.1080p",
                &[file("doc.mkv", 5000)],
                &["forbidden.phrase".to_string()]
            ),
            ClassifyOutcome::Category(2040)
        );
        assert_eq!(
            classify_torrent(
                "My.Forbidden_Phrase.Release",
                &[file("a.mkv", 5000)],
                &["forbidden phrase".to_string()]
            ),
            ClassifyOutcome::Blocked
        );
        for variant in ["12 y.o. nude", "12 y o xxx", "14y.o.porn"] {
            assert_eq!(
                classify_torrent(variant, &[file("clip.mp4", 5000)], &[]),
                ClassifyOutcome::Blocked,
                "expected {variant:?} to be blocked"
            );
        }
    }
}
