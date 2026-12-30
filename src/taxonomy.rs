use std::collections::BTreeSet;

/// Newznab/Torznab category entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Category {
    pub id: u32,
    pub name: &'static str,
    pub parent_id: Option<u32>,
}

/// Parent category paired with its child subcategories for UI/API rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryNode {
    pub category: Category,
    pub children: Vec<Category>,
}

const OTHER_CATEGORY_ID: u32 = 8000;
const ADULT_CATEGORY_ID: u32 = 6000;

static CATEGORIES: &[Category] = &[
    // 1000 Console
    Category {
        id: 1000,
        name: "Console",
        parent_id: None,
    },
    Category {
        id: 1010,
        name: "Console/NDS",
        parent_id: Some(1000),
    },
    Category {
        id: 1020,
        name: "Console/PSP",
        parent_id: Some(1000),
    },
    Category {
        id: 1030,
        name: "Console/Wii",
        parent_id: Some(1000),
    },
    Category {
        id: 1040,
        name: "Console/XBox",
        parent_id: Some(1000),
    },
    Category {
        id: 1050,
        name: "Console/XBox 360",
        parent_id: Some(1000),
    },
    Category {
        id: 1060,
        name: "Console/Wiiware",
        parent_id: Some(1000),
    },
    Category {
        id: 1070,
        name: "Console/XBox 360 DLC",
        parent_id: Some(1000),
    },
    Category {
        id: 1080,
        name: "Console/PS3",
        parent_id: Some(1000),
    },
    Category {
        id: 1090,
        name: "Console/Other",
        parent_id: Some(1000),
    },
    Category {
        id: 1110,
        name: "Console/3DS",
        parent_id: Some(1000),
    },
    Category {
        id: 1120,
        name: "Console/PS Vita",
        parent_id: Some(1000),
    },
    Category {
        id: 1130,
        name: "Console/WiiU",
        parent_id: Some(1000),
    },
    Category {
        id: 1140,
        name: "Console/XBox One",
        parent_id: Some(1000),
    },
    Category {
        id: 1180,
        name: "Console/PS4",
        parent_id: Some(1000),
    },
    // 2000 Movies
    Category {
        id: 2000,
        name: "Movies",
        parent_id: None,
    },
    Category {
        id: 2010,
        name: "Movies/Foreign",
        parent_id: Some(2000),
    },
    Category {
        id: 2020,
        name: "Movies/Other",
        parent_id: Some(2000),
    },
    Category {
        id: 2030,
        name: "Movies/SD",
        parent_id: Some(2000),
    },
    Category {
        id: 2040,
        name: "Movies/HD",
        parent_id: Some(2000),
    },
    Category {
        id: 2045,
        name: "Movies/UHD",
        parent_id: Some(2000),
    },
    Category {
        id: 2050,
        name: "Movies/BluRay",
        parent_id: Some(2000),
    },
    Category {
        id: 2060,
        name: "Movies/3D",
        parent_id: Some(2000),
    },
    Category {
        id: 2070,
        name: "Movies/DVD",
        parent_id: Some(2000),
    },
    Category {
        id: 2080,
        name: "Movies/WEB-DL",
        parent_id: Some(2000),
    },
    // 3000 Audio
    Category {
        id: 3000,
        name: "Audio",
        parent_id: None,
    },
    Category {
        id: 3010,
        name: "Audio/MP3",
        parent_id: Some(3000),
    },
    Category {
        id: 3020,
        name: "Audio/Video",
        parent_id: Some(3000),
    },
    Category {
        id: 3030,
        name: "Audio/Audiobook",
        parent_id: Some(3000),
    },
    Category {
        id: 3040,
        name: "Audio/Lossless",
        parent_id: Some(3000),
    },
    Category {
        id: 3050,
        name: "Audio/Other",
        parent_id: Some(3000),
    },
    Category {
        id: 3060,
        name: "Audio/Foreign",
        parent_id: Some(3000),
    },
    // 4000 PC
    Category {
        id: 4000,
        name: "PC",
        parent_id: None,
    },
    Category {
        id: 4010,
        name: "PC/0day",
        parent_id: Some(4000),
    },
    Category {
        id: 4020,
        name: "PC/ISO",
        parent_id: Some(4000),
    },
    Category {
        id: 4030,
        name: "PC/Mac",
        parent_id: Some(4000),
    },
    Category {
        id: 4040,
        name: "PC/Mobile-Other",
        parent_id: Some(4000),
    },
    Category {
        id: 4050,
        name: "PC/Games",
        parent_id: Some(4000),
    },
    Category {
        id: 4060,
        name: "PC/Mobile-iOS",
        parent_id: Some(4000),
    },
    Category {
        id: 4070,
        name: "PC/Mobile-Android",
        parent_id: Some(4000),
    },
    // 5000 TV
    Category {
        id: 5000,
        name: "TV",
        parent_id: None,
    },
    Category {
        id: 5010,
        name: "TV/WEB-DL",
        parent_id: Some(5000),
    },
    Category {
        id: 5020,
        name: "TV/Foreign",
        parent_id: Some(5000),
    },
    Category {
        id: 5030,
        name: "TV/SD",
        parent_id: Some(5000),
    },
    Category {
        id: 5040,
        name: "TV/HD",
        parent_id: Some(5000),
    },
    Category {
        id: 5045,
        name: "TV/UHD",
        parent_id: Some(5000),
    },
    Category {
        id: 5050,
        name: "TV/Other",
        parent_id: Some(5000),
    },
    Category {
        id: 5060,
        name: "TV/Sport",
        parent_id: Some(5000),
    },
    Category {
        id: 5070,
        name: "TV/Anime",
        parent_id: Some(5000),
    },
    Category {
        id: 5080,
        name: "TV/Documentary",
        parent_id: Some(5000),
    },
    Category {
        id: 5090,
        name: "TV/x265",
        parent_id: Some(5000),
    },
    // 6000 XXX
    Category {
        id: 6000,
        name: "XXX",
        parent_id: None,
    },
    Category {
        id: 6010,
        name: "XXX/DVD",
        parent_id: Some(6000),
    },
    Category {
        id: 6020,
        name: "XXX/WMV",
        parent_id: Some(6000),
    },
    Category {
        id: 6030,
        name: "XXX/XviD",
        parent_id: Some(6000),
    },
    Category {
        id: 6040,
        name: "XXX/x264",
        parent_id: Some(6000),
    },
    Category {
        id: 6045,
        name: "XXX/UHD",
        parent_id: Some(6000),
    },
    Category {
        id: 6050,
        name: "XXX/Pack",
        parent_id: Some(6000),
    },
    Category {
        id: 6060,
        name: "XXX/ImageSet",
        parent_id: Some(6000),
    },
    Category {
        id: 6070,
        name: "XXX/Other",
        parent_id: Some(6000),
    },
    Category {
        id: 6080,
        name: "XXX/SD",
        parent_id: Some(6000),
    },
    Category {
        id: 6090,
        name: "XXX/WEB-DL",
        parent_id: Some(6000),
    },
    // 7000 Books
    Category {
        id: 7000,
        name: "Books",
        parent_id: None,
    },
    Category {
        id: 7010,
        name: "Books/Mags",
        parent_id: Some(7000),
    },
    Category {
        id: 7020,
        name: "Books/EBook",
        parent_id: Some(7000),
    },
    Category {
        id: 7030,
        name: "Books/Comics",
        parent_id: Some(7000),
    },
    Category {
        id: 7040,
        name: "Books/Technical",
        parent_id: Some(7000),
    },
    Category {
        id: 7050,
        name: "Books/Other",
        parent_id: Some(7000),
    },
    Category {
        id: 7060,
        name: "Books/Foreign",
        parent_id: Some(7000),
    },
    // 8000 Other
    Category {
        id: 8000,
        name: "Other",
        parent_id: None,
    },
    Category {
        id: 8010,
        name: "Other/Misc",
        parent_id: Some(8000),
    },
    Category {
        id: 8020,
        name: "Other/Hashed",
        parent_id: Some(8000),
    },
];

/// Return all supported Newznab/Torznab categories.
pub fn all() -> &'static [Category] {
    CATEGORIES
}

/// Return categories grouped as root parents with their ordered subcategories.
pub fn tree() -> Vec<CategoryNode> {
    CATEGORIES
        .iter()
        .filter(|cat| cat.parent_id.is_none())
        .map(|parent| CategoryNode {
            category: *parent,
            children: CATEGORIES
                .iter()
                .filter(|child| child.parent_id == Some(parent.id))
                .copied()
                .collect(),
        })
        .collect()
}

/// Look up a category by numeric Newznab/Torznab ID.
pub fn by_id(id: u32) -> Option<&'static Category> {
    CATEGORIES.iter().find(|cat| cat.id == id)
}

/// Look up a category by case-insensitive exact name (e.g. `"TV/HD"` or `"movies"`).
pub fn by_name(name: &str) -> Option<&'static Category> {
    let trimmed = name.trim();
    CATEGORIES
        .iter()
        .find(|cat| cat.name.eq_ignore_ascii_case(trimmed))
}

/// Return the root category ID for `id`, falling back to `other_id()` (`8000`) when unknown.
pub fn root_id(id: u32) -> u32 {
    match by_id(id) {
        Some(cat) => cat.parent_id.unwrap_or(cat.id),
        None => OTHER_CATEGORY_ID,
    }
}

/// Return the fallback "Other" category ID (`8000`).
pub fn other_id() -> u32 {
    OTHER_CATEGORY_ID
}

/// Return true if `id` belongs to the adult (`6000` / `XXX`) category hierarchy.
pub fn is_adult(id: u32) -> bool {
    root_id(id) == ADULT_CATEGORY_ID
}

/// Expand requested category filters for query matching:
/// - Parent IDs expand to include all of their child IDs.
/// - Child IDs expand to also include their parent ID so items tagged with the broad parent still match.
pub fn expand_filter_ids(requested: &[u32]) -> Vec<u32> {
    let mut expanded = BTreeSet::new();
    for &id in requested {
        expanded.insert(id);
        if let Some(cat) = by_id(id) {
            match cat.parent_id {
                Some(parent_id) => {
                    expanded.insert(parent_id);
                }
                None => {
                    for child in CATEGORIES.iter().filter(|c| c.parent_id == Some(cat.id)) {
                        expanded.insert(child.id);
                    }
                }
            }
        }
    }
    expanded.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_categories_have_valid_parents_and_unique_ids() {
        let mut seen = BTreeSet::new();
        for cat in all() {
            assert!(seen.insert(cat.id), "duplicate category id {}", cat.id);
            if let Some(parent_id) = cat.parent_id {
                let parent = by_id(parent_id).expect("parent category must exist");
                assert!(parent.parent_id.is_none(), "parent must be a root category");
            }
        }
        assert_eq!(tree().len(), 8);
    }

    #[test]
    fn lookup_by_id_and_name() {
        let tv_hd = by_id(5040).expect("5040 exists");
        assert_eq!(tv_hd.name, "TV/HD");
        assert_eq!(tv_hd.parent_id, Some(5000));

        assert_eq!(by_name("tv/hd").map(|c| c.id), Some(5040));
        assert_eq!(by_name("  MOVIES/WEB-DL ").map(|c| c.id), Some(2080));
        assert!(by_name("nonexistent").is_none());
    }

    #[test]
    fn root_other_and_adult_helpers() {
        assert_eq!(root_id(5040), 5000);
        assert_eq!(root_id(5000), 5000);
        assert_eq!(root_id(99999), other_id());
        assert_eq!(other_id(), 8000);

        assert!(is_adult(6000));
        assert!(is_adult(6045));
        assert!(!is_adult(5040));
        assert!(!is_adult(99999));
    }

    #[test]
    fn expand_filter_ids_handles_parent_and_child() {
        let tv_expanded = expand_filter_ids(&[5000]);
        assert!(tv_expanded.contains(&5000));
        assert!(tv_expanded.contains(&5010));
        assert!(tv_expanded.contains(&5040));
        assert!(tv_expanded.contains(&5090));
        assert!(!tv_expanded.contains(&2000));

        let tv_hd_expanded = expand_filter_ids(&[5040]);
        assert_eq!(tv_hd_expanded, vec![5000, 5040]);

        let unknown_expanded = expand_filter_ids(&[9999]);
        assert_eq!(unknown_expanded, vec![9999]);
    }
}
