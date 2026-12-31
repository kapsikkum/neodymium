use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rust_embed::RustEmbed;

use crate::db::{SourceRecord, Store};
use crate::sites::engine::CompiledSite;
use crate::sites::schema::{SiteDefinition, SiteError};

/// Embedded built-in YAML torrent site definitions bundled into the binary.
#[derive(RustEmbed)]
#[folder = "sites/"]
pub struct EmbeddedSites;

/// Validated site definition paired with its persisted `SourceRecord` metadata.
#[derive(Debug, Clone)]
pub struct LoadedSite {
    pub source_id: u64,
    pub slug: String,
    pub name: String,
    pub enabled: bool,
    pub is_builtin: bool,
    pub definition_yaml: String,
    pub definition: SiteDefinition,
    pub compiled: Arc<CompiledSite>,
}

struct RegistryInner {
    store: Store,
    sites_dir: PathBuf,
    builtin_slugs: HashSet<String>,
    mutation_lock: Mutex<()>,
    sites: RwLock<HashMap<String, LoadedSite>>,
    generation: AtomicU64,
}

/// Hot-reloadable registry managing embedded built-in and disk/DB custom site definitions.
#[derive(Clone)]
pub struct SiteRegistry {
    inner: Arc<RegistryInner>,
}

impl SiteRegistry {
    /// Sync embedded built-in definitions without overwriting user edits or `enabled` flags,
    /// merge YAML files from `sites_dir`, and populate the in-memory registry.
    pub fn open(store: Store, sites_dir: PathBuf) -> Result<Self, SiteError> {
        let mut builtin_slugs = HashSet::new();

        for (file_name, yaml) in iter_embedded_yamls() {
            let def = match SiteDefinition::from_yaml(&yaml) {
                Ok(def) => def,
                Err(err) => {
                    tracing::error!(file = %file_name, error = %err, "invalid embedded site yaml");
                    return Err(err);
                }
            };
            builtin_slugs.insert(def.slug.clone());

            match store.get_source_by_slug(&def.slug)? {
                None => {
                    let record = SourceRecord {
                        id: 0,
                        slug: def.slug.clone(),
                        name: def.name.clone(),
                        kind: "site".to_string(),
                        url: Some(def.base_url.clone()),
                        enabled: def.enabled,
                        definition_yaml: Some(yaml),
                        is_builtin: true,
                        created_at: 0,
                        updated_at: 0,
                    };
                    store.upsert_source(&record)?;
                }
                Some(mut existing) => {
                    if existing
                        .definition_yaml
                        .as_deref()
                        .unwrap_or("")
                        .trim()
                        .is_empty()
                    {
                        existing.definition_yaml = Some(yaml);
                        existing.is_builtin = true;
                        if existing.url.is_none() {
                            existing.url = Some(def.base_url.clone());
                        }
                        store.upsert_source(&existing)?;
                    }
                }
            }
        }

        let registry = Self {
            inner: Arc::new(RegistryInner {
                store,
                sites_dir,
                builtin_slugs,
                mutation_lock: Mutex::new(()),
                sites: RwLock::new(HashMap::new()),
                generation: AtomicU64::new(0),
            }),
        };

        registry.reload_from_disk()?;
        Ok(registry)
    }

    /// Return the monotonic revision counter incremented on every successful mutation or reload.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// Re-scan `sites_dir` for `.yaml`/`.yml` files, merge valid definitions into `Store`
    /// (preserving `enabled` flags for existing slugs), and rebuild the in-memory cache.
    pub fn reload_from_disk(&self) -> Result<usize, SiteError> {
        let _mutation_guard = self
            .inner
            .mutation_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        merge_dir_into_store(
            &self.inner.store,
            &self.inner.sites_dir,
            &self.inner.builtin_slugs,
        )?;
        self.refresh_cache()
    }

    /// Return all loaded site definitions sorted alphabetically by slug.
    pub fn list_definitions(&self) -> Vec<LoadedSite> {
        let guard = self
            .inner
            .sites
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items: Vec<LoadedSite> = guard.values().cloned().collect();
        items.sort_by(|a, b| a.slug.cmp(&b.slug));
        items
    }

    /// Return only enabled site definitions sorted alphabetically by slug.
    pub fn enabled_definitions(&self) -> Vec<LoadedSite> {
        let guard = self
            .inner
            .sites
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items: Vec<LoadedSite> = guard.values().filter(|s| s.enabled).cloned().collect();
        items.sort_by(|a, b| a.slug.cmp(&b.slug));
        items
    }

    /// Fetch a single loaded site definition by slug.
    pub fn get_definition(&self, slug: &str) -> Option<LoadedSite> {
        let guard = self
            .inner
            .sites
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(slug).cloned()
    }

    /// Validate and save a YAML site definition to `Store`, write `sites_dir/<slug>.yaml`,
    /// and immediately update the in-memory cache.
    pub fn save_definition(
        &self,
        yaml: &str,
        enabled: Option<bool>,
    ) -> Result<LoadedSite, SiteError> {
        let _mutation_guard = self
            .inner
            .mutation_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let def = SiteDefinition::from_yaml(yaml)?;
        let compiled = Arc::new(CompiledSite::from_definition(&def)?);
        let existing = self.inner.store.get_source_by_slug(&def.slug)?;
        let is_builtin = self.inner.builtin_slugs.contains(&def.slug)
            || existing.as_ref().is_some_and(|r| r.is_builtin);
        let resolved_enabled =
            enabled.unwrap_or_else(|| existing.as_ref().map(|r| r.enabled).unwrap_or(def.enabled));

        let file_path = self.inner.sites_dir.join(format!("{}.yaml", def.slug));
        write_file_atomic(&self.inner.sites_dir, &def.slug, &file_path, yaml)?;

        let record = SourceRecord {
            id: existing.as_ref().map(|r| r.id).unwrap_or(0),
            slug: def.slug.clone(),
            name: def.name.clone(),
            kind: "site".to_string(),
            url: Some(def.base_url.clone()),
            enabled: resolved_enabled,
            definition_yaml: Some(yaml.to_string()),
            is_builtin,
            created_at: existing.as_ref().map(|r| r.created_at).unwrap_or(0),
            updated_at: 0,
        };
        let saved = self.inner.store.upsert_source(&record)?;

        let loaded = LoadedSite {
            source_id: saved.id,
            slug: saved.slug.clone(),
            name: saved.name.clone(),
            enabled: saved.enabled,
            is_builtin: saved.is_builtin,
            definition_yaml: yaml.to_string(),
            definition: def,
            compiled,
        };
        self.insert_cache(loaded.clone());
        Ok(loaded)
    }

    /// Enable or disable an existing site definition in `Store` and in memory.
    pub fn set_enabled(&self, slug: &str, enabled: bool) -> Result<LoadedSite, SiteError> {
        let _mutation_guard = self
            .inner
            .mutation_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut record = self
            .inner
            .store
            .get_source_by_slug(slug)?
            .filter(|r| r.kind == "site")
            .ok_or_else(|| SiteError::NotFound(slug.to_string()))?;
        record.enabled = enabled;
        record.updated_at = 0;
        let saved = self.inner.store.upsert_source(&record)?;

        let yaml = saved.definition_yaml.clone().unwrap_or_default();
        let def = SiteDefinition::from_yaml(&yaml)?;
        let compiled = Arc::new(CompiledSite::from_definition(&def)?);
        let loaded = LoadedSite {
            source_id: saved.id,
            slug: saved.slug.clone(),
            name: saved.name.clone(),
            enabled: saved.enabled,
            is_builtin: saved.is_builtin,
            definition_yaml: yaml,
            definition: def,
            compiled,
        };
        self.insert_cache(loaded.clone());
        Ok(loaded)
    }

    /// Delete a custom site definition, or reset a built-in site back to its embedded YAML.
    pub fn delete_definition(&self, slug: &str) -> Result<bool, SiteError> {
        let _mutation_guard = self
            .inner
            .mutation_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(existing) = self
            .inner
            .store
            .get_source_by_slug(slug)?
            .filter(|r| r.kind == "site")
        else {
            return Ok(false);
        };

        remove_disk_files(&self.inner.sites_dir, slug);

        if self.inner.builtin_slugs.contains(slug) {
            let embedded = embedded_yaml_for_slug(slug)
                .ok_or_else(|| SiteError::NotFound(slug.to_string()))?;
            let def = SiteDefinition::from_yaml(&embedded)?;
            let compiled = Arc::new(CompiledSite::from_definition(&def)?);
            let reset = SourceRecord {
                id: existing.id,
                slug: def.slug.clone(),
                name: def.name.clone(),
                kind: "site".to_string(),
                url: Some(def.base_url.clone()),
                enabled: existing.enabled,
                definition_yaml: Some(embedded.clone()),
                is_builtin: true,
                created_at: existing.created_at,
                updated_at: 0,
            };
            let saved = self.inner.store.upsert_source(&reset)?;
            self.insert_cache(LoadedSite {
                source_id: saved.id,
                slug: saved.slug,
                name: saved.name,
                enabled: saved.enabled,
                is_builtin: true,
                definition_yaml: embedded,
                definition: def,
                compiled,
            });
            return Ok(true);
        }

        let deleted = self.inner.store.delete_source(existing.id)?;
        let mut guard = self
            .inner
            .sites
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = guard.remove(slug);
        if deleted || removed.is_some() {
            self.inner.generation.fetch_add(1, Ordering::AcqRel);
        }
        Ok(deleted)
    }

    fn refresh_cache(&self) -> Result<usize, SiteError> {
        let mut map = HashMap::new();
        for rec in self.inner.store.list_sources()? {
            if rec.kind != "site" {
                continue;
            }
            let Some(yaml) = rec.definition_yaml.clone() else {
                tracing::warn!(slug = %rec.slug, "site source missing definition_yaml");
                continue;
            };
            match SiteDefinition::from_yaml(&yaml)
                .and_then(|def| CompiledSite::from_definition(&def).map(|compiled| (compiled, def)))
            {
                Ok((compiled, def)) => {
                    map.insert(
                        rec.slug.clone(),
                        LoadedSite {
                            source_id: rec.id,
                            slug: rec.slug,
                            name: rec.name,
                            enabled: rec.enabled,
                            is_builtin: rec.is_builtin,
                            definition_yaml: yaml,
                            definition: def,
                            compiled: Arc::new(compiled),
                        },
                    );
                }
                Err(err) => {
                    tracing::error!(slug = %rec.slug, error = %err, "skipping invalid stored site yaml");
                }
            }
        }
        let count = map.len();
        let mut guard = self
            .inner
            .sites
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = map;
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
        Ok(count)
    }

    fn insert_cache(&self, loaded: LoadedSite) {
        let mut guard = self
            .inner
            .sites
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(loaded.slug.clone(), loaded);
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
    }
}

fn iter_embedded_yamls() -> Vec<(String, String)> {
    let mut files: Vec<String> = EmbeddedSites::iter()
        .map(|f| f.to_string())
        .filter(|name| is_yaml_filename(name))
        .collect();
    files.sort();

    let mut out = Vec::with_capacity(files.len());
    for name in files {
        if let Some(asset) = EmbeddedSites::get(&name) {
            if let Ok(yaml) = std::str::from_utf8(asset.data.as_ref()) {
                out.push((name, yaml.to_string()));
            }
        }
    }
    out
}

fn embedded_yaml_for_slug(slug: &str) -> Option<String> {
    for (_, yaml) in iter_embedded_yamls() {
        if let Ok(def) = SiteDefinition::from_yaml(&yaml) {
            if def.slug == slug {
                return Some(yaml);
            }
        }
    }
    None
}

fn merge_dir_into_store(
    store: &Store,
    sites_dir: &Path,
    builtin_slugs: &HashSet<String>,
) -> Result<(), SiteError> {
    if !sites_dir.is_dir() {
        return Ok(());
    }

    let mut paths = Vec::new();
    for entry in std::fs::read_dir(sites_dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if is_yaml_filename(name) {
                    paths.push(path);
                }
            }
        }
    }
    paths.sort();

    for path in paths {
        let yaml = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to read site yaml");
                continue;
            }
        };
        let def = match SiteDefinition::from_yaml(&yaml) {
            Ok(def) => def,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "skipping invalid disk site yaml");
                continue;
            }
        };

        let existing = store.get_source_by_slug(&def.slug)?;
        let is_builtin =
            builtin_slugs.contains(&def.slug) || existing.as_ref().is_some_and(|r| r.is_builtin);
        let enabled = existing.as_ref().map(|r| r.enabled).unwrap_or(def.enabled);

        let record = SourceRecord {
            id: existing.as_ref().map(|r| r.id).unwrap_or(0),
            slug: def.slug.clone(),
            name: def.name.clone(),
            kind: "site".to_string(),
            url: Some(def.base_url.clone()),
            enabled,
            definition_yaml: Some(yaml),
            is_builtin,
            created_at: existing.as_ref().map(|r| r.created_at).unwrap_or(0),
            updated_at: 0,
        };
        store.upsert_source(&record)?;
    }

    Ok(())
}

fn remove_disk_files(sites_dir: &Path, slug: &str) {
    if let Err(err) = crate::sites::schema::validate_slug(slug) {
        tracing::warn!(slug = %slug, error = %err, "refusing to remove disk files for invalid site slug");
        return;
    }
    for ext in ["yaml", "yml"] {
        let path = sites_dir.join(format!("{slug}.{ext}"));
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn write_file_atomic(
    sites_dir: &Path,
    slug: &str,
    target: &Path,
    contents: &str,
) -> Result<(), SiteError> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(sites_dir)?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = sites_dir.join(format!(".{slug}.yaml.{}.{seq}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    if let Err(err) = file
        .write_all(contents.as_bytes())
        .and_then(|_| file.sync_all())
    {
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    drop(file);

    if let Err(err) = std::fs::rename(&tmp_path, target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn is_yaml_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".yaml") || lower.ends_with(".yml")
}
