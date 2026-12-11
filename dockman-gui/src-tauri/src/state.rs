use anyhow::{Context, Result};
use dockman_core::{ComposeDir, HostConfig};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use uuid::Uuid;

pub struct HostStore {
    inner: Mutex<Vec<StoredHost>>,
    path: PathBuf,
}

#[derive(Clone)]
struct StoredHost {
    config: HostConfig,
    instance: Uuid,
}

impl From<HostConfig> for StoredHost {
    fn from(config: HostConfig) -> Self {
        Self {
            config,
            instance: Uuid::new_v4(),
        }
    }
}

impl HostStore {
    pub fn load() -> Result<Self> {
        Self::load_at(config_path()?)
    }

    fn load_at(path: PathBuf) -> Result<Self> {
        let hosts: Vec<HostConfig> = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw).context("parsing hosts.json")?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error).context("reading hosts.json"),
        };
        Ok(Self {
            inner: Mutex::new(hosts.into_iter().map(StoredHost::from).collect()),
            path,
        })
    }

    pub fn list(&self) -> Vec<HostConfig> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.config.clone())
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<HostConfig> {
        self.scan_target(id).map(|(host, _)| host)
    }

    pub fn scan_target(&self, id: &str) -> Option<(HostConfig, Uuid)> {
        self.inner
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.config.id == id)
            .map(|entry| (entry.config.clone(), entry.instance))
    }

    pub fn upsert(&self, host: HostConfig) -> Result<()> {
        self.edit(|hosts| {
            let entry = StoredHost::from(host);
            if let Some(existing) = hosts.iter_mut().find(|h| h.config.id == entry.config.id) {
                *existing = entry;
            } else {
                hosts.push(entry);
            }
            Ok(true)
        })
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        self.edit(|hosts| {
            let previous_len = hosts.len();
            hosts.retain(|entry| entry.config.id != id);
            Ok(previous_len != hosts.len())
        })
    }

    pub fn edit_host(&self, id: &str, edit: impl FnOnce(&mut HostConfig)) -> Result<()> {
        self.edit(|hosts| {
            let host = hosts
                .iter_mut()
                .find(|entry| entry.config.id == id)
                .context("unknown host")?;
            edit(&mut host.config);
            Ok(true)
        })
    }

    pub fn merge_discovery(
        &self,
        original: &HostConfig,
        instance: Uuid,
        found: &[ComposeDir],
    ) -> Result<()> {
        self.edit(|hosts| {
            let host = hosts
                .iter_mut()
                .find(|entry| entry.instance == instance)
                .context("host was removed or replaced during container scan")?;
            let dirs = &mut host.config.compose_dirs;
            let previous_len = dirs.len();
            for dir in found {
                // The scan only adds newly found entries. A directory the user
                // removed while the scan was running stays removed.
                if !original.compose_dirs.iter().any(|item| item.id == dir.id)
                    && !dirs.iter().any(|item| item.id == dir.id)
                {
                    dirs.push(dir.clone());
                }
            }
            Ok(previous_len != dirs.len())
        })
    }

    fn edit(&self, change: impl FnOnce(&mut Vec<StoredHost>) -> Result<bool>) -> Result<()> {
        let mut current = self.inner.lock().unwrap();
        let mut candidate = current.clone();
        if change(&mut candidate)? {
            self.persist(&candidate)?;
            *current = candidate;
        }
        Ok(())
    }

    fn persist(&self, hosts: &[StoredHost]) -> Result<()> {
        let parent = self.path.parent().context("finding hosts.json directory")?;
        fs::create_dir_all(parent)?;
        let configs: Vec<_> = hosts.iter().map(|entry| &entry.config).collect();
        let raw = serde_json::to_vec_pretty(&configs)?;
        let temporary = parent.join(format!(".hosts-{}.tmp", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).context("staging hosts.json")?;
        let result = (|| {
            file.write_all(&raw).context("writing staged hosts.json")?;
            file.sync_all().context("syncing staged hosts.json")?;
            drop(file);
            fs::rename(&temporary, &self.path).context("publishing hosts.json")
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result
    }
}

fn config_path() -> Result<PathBuf> {
    let dir = dirs::config_dir()
        .context("could not determine config dir")?
        .join("dockman");
    Ok(dir.join("hosts.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        directory: PathBuf,
        store: HostStore,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!("dockman-test-{}", Uuid::new_v4()));
            fs::create_dir(&directory).unwrap();
            let store = HostStore::load_at(directory.join("hosts.json")).unwrap();
            store.upsert(host("Original", vec![dir("old")])).unwrap();
            Self { directory, store }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn host(label: &str, compose_dirs: Vec<ComposeDir>) -> HostConfig {
        HostConfig {
            id: "fixture".to_string(),
            ssh_alias: "fixture".to_string(),
            label: label.to_string(),
            compose_dirs,
        }
    }

    fn dir(name: &str) -> ComposeDir {
        ComposeDir {
            id: format!("/{name}"),
            path: format!("/{name}"),
            label: name.to_string(),
        }
    }

    #[test]
    fn failed_publication_keeps_memory_and_cleans_the_staged_file() {
        let fixture = Fixture::new();
        let stored = fixture.store.list();
        let backup = fixture.directory.join("original.json");
        fs::rename(&fixture.store.path, &backup).unwrap();
        fs::create_dir(&fixture.store.path).unwrap();

        assert!(fixture.store.upsert(host("New", vec![])).is_err());
        assert!(fixture.store.remove("fixture").is_err());
        assert_eq!(fixture.store.list(), stored);
        assert_eq!(HostStore::load_at(backup).unwrap().list(), stored);
        assert_eq!(fs::read_dir(&fixture.directory).unwrap().count(), 2);
    }

    #[test]
    fn discovery_preserves_current_edits_and_persists_only_new_directories() {
        let fixture = Fixture::new();
        let (original, instance) = fixture.store.scan_target("fixture").unwrap();
        fixture
            .store
            .edit_host("fixture", |current| {
                current.label = "Renamed".into();
                current.compose_dirs = vec![dir("manual")];
            })
            .unwrap();

        let mut stale_manual = dir("manual");
        stale_manual.label = "Discovered label".into();
        fixture
            .store
            .merge_discovery(
                &original,
                instance,
                &[dir("old"), stale_manual, dir("new"), dir("new")],
            )
            .unwrap();
        let expected = vec![host("Renamed", vec![dir("manual"), dir("new")])];
        assert_eq!(fixture.store.list(), expected);
        assert_eq!(
            HostStore::load_at(fixture.store.path.clone())
                .unwrap()
                .list(),
            expected
        );
    }

    #[test]
    fn discovery_cannot_restore_a_removed_or_replaced_host() {
        let fixture = Fixture::new();
        let (original, instance) = fixture.store.scan_target("fixture").unwrap();
        fixture.store.remove("fixture").unwrap();
        assert!(fixture
            .store
            .merge_discovery(&original, instance, &[dir("new")])
            .is_err());
        assert!(fixture.store.list().is_empty());

        let replacement = host("Replacement", vec![]);
        fixture.store.upsert(replacement.clone()).unwrap();
        assert!(fixture
            .store
            .merge_discovery(&original, instance, &[dir("new")])
            .is_err());
        assert_eq!(fixture.store.list(), vec![replacement]);
    }
}
