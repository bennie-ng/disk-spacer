//! Finds folders that can be removed to free space, from the index alone:
//! a table of known places and names, grouped by what they are.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

use crate::{index, Result};

/// Folders of one kind, such as package caches.
pub struct Group {
    pub title: &'static str,
    /// True when what is removed comes back by itself: rebuilt or downloaded
    /// again by the tool that made it. False when it may hold something the
    /// owner made or chose to keep.
    pub safe: bool,
    /// What these folders are and what removing them costs.
    pub what: &'static str,
    /// Where to look, and how to remove what is found there.
    finds: &'static [(Find, &'static str)],
}

enum Find {
    /// This folder. `~` is the home folder.
    At(&'static str),
    /// Each folder directly inside this one.
    In(&'static str),
    /// Each folder directly inside any folder whose path ends like this.
    InAny(&'static [&'static str]),
    /// Any folder of this name that holds one of the folders in `has` (if
    /// any are given) and sits beside all of those in `beside`.
    Named { name: &'static str, has: &'static [&'static str], beside: &'static [&'static str] },
}
use Find::*;

const fn named(name: &'static str, has: &'static [&'static str]) -> Find {
    Named { name, has, beside: &[] }
}

/// Earlier entries win where two match the same folder.
pub const GROUPS: &[Group] = &[
    Group {
        title: "Xcode build output",
        safe: true,
        what: "Build products, indexes and debug symbols. Xcode makes them again on the next build or when a device connects, which takes longer once.",
        finds: &[
            (At("~/Library/Developer/Xcode/DerivedData"), "Quit Xcode, then delete the folder."),
            (At("~/Library/Developer/Xcode/iOS DeviceSupport"), "Delete the folder."),
            (At("~/Library/Developer/Xcode/watchOS DeviceSupport"), "Delete the folder."),
            (At("~/Library/Developer/Xcode/tvOS DeviceSupport"), "Delete the folder."),
            (At("~/Library/Developer/Xcode/UserData/Previews"), "Delete the folder."),
            (At("~/Library/Developer/CoreSimulator/Caches"), "Delete the folder."),
            (named("DerivedData", &[]), "Quit Xcode, then delete the folder."),
        ],
    },
    Group {
        title: "Package caches",
        safe: true,
        what: "Downloads kept by package managers so that the next install is quicker. Anything still needed is downloaded again.",
        finds: &[
            (At("~/.npm"), "npm cache clean --force"),
            (At("~/Library/Caches/Yarn"), "yarn cache clean"),
            (At("~/Library/pnpm/store"), "pnpm store prune"),
            (At("~/Library/Caches/pnpm"), "pnpm store prune"),
            (At("~/.bun/install/cache"), "bun pm cache rm"),
            (At("~/Library/Caches/pip"), "pip cache purge"),
            (At("~/Library/Caches/pypoetry"), "poetry cache clear --all ."),
            (At("~/.cache/uv"), "uv cache clean"),
            (At("~/Library/Caches/CocoaPods"), "pod cache clean --all"),
            (At("~/Library/Caches/Homebrew"), "brew cleanup -s"),
            (At("~/.gradle/caches"), "Stop Gradle, then delete the folder."),
            (At("~/.cargo/registry"), "Delete the folder."),
            (At("~/.pub-cache"), "dart pub cache clean"),
            (At("~/go/pkg/mod"), "go clean -modcache"),
            (At("~/.cache/huggingface"), "huggingface-cli delete-cache, or delete the folder."),
            (At("~/Library/Caches/ms-playwright"), "Delete the folder."),
            (At("~/.cache/puppeteer"), "Delete the folder."),
        ],
    },
    Group {
        title: "Project dependencies and build output",
        safe: true,
        what: "Packages installed into a project and what its builds left behind. The project's own tools put them back; the next build or install takes longer.",
        finds: &[
            (named("node_modules", &[]), "Delete the folder. npm install (or yarn, pnpm) brings it back."),
            (named("target", &["debug", "release"]), "cargo clean"),
            (named(".build", &["debug", "release", "checkouts", "artifacts"]), "swift package clean"),
            (named("Pods", &["Target Support Files", "Pods.xcodeproj"]), "Delete the folder. pod install brings it back."),
            (named("build", &["intermediates"]), "./gradlew clean"),
            (named(".next", &["cache", "server", "static"]), "Delete the folder. The next build makes it again."),
            (named(".dart_tool", &[]), "flutter clean"),
            (
                Named { name: "Library", has: &[], beside: &["Assets", "ProjectSettings"] },
                "Delete the folder with the project closed. Unity imports every asset again when the project is next opened.",
            ),
        ],
    },
    Group {
        title: "App caches",
        safe: true,
        what: "What apps keep to start and load faster. An app builds its cache again as it is used.",
        finds: &[
            (In("~/Library/Caches"), "Quit the app, then delete the folder."),
            (At("~/Library/Logs"), "Delete what is inside."),
        ],
    },
    Group {
        title: "Simulators",
        safe: false,
        what: "Xcode's simulated devices, with the apps and data installed in each, and the system images they run.",
        finds: &[
            (
                At("~/Library/Developer/CoreSimulator/Devices"),
                "xcrun simctl delete unavailable removes the devices no installed Xcode can run. xcrun simctl erase all empties the rest and loses the app data in them.",
            ),
            (In("/Library/Developer/CoreSimulator/Volumes"), "Xcode, Settings, Components: remove the systems you don't test on."),
            (In("/Library/Developer/CoreSimulator/Images"), "Xcode, Settings, Components: remove the systems you don't test on."),
            (
                In("/System/Library/AssetsV2/com_apple_MobileAsset_iOSSimulatorRuntime"),
                "Xcode, Settings, Components: remove the systems you don't test on.",
            ),
        ],
    },
    Group {
        title: "Working copies made by Claude",
        safe: false,
        what: "Git worktrees that Claude sessions worked in. One may hold changes that were never committed or pushed.",
        finds: &[(
            InAny(&[".claude", "worktrees"]),
            "In the project, run git worktree list, check each with git status, then git worktree remove the finished ones.",
        )],
    },
    Group {
        title: "Temporary files",
        safe: false,
        what: "Scratch space that macOS empties at restart. A program that is still running may be using what is there.",
        finds: &[(In("/private/tmp"), "Restart the Mac, or delete it once nothing is using it.")],
    },
    Group {
        title: "Docker",
        safe: false,
        what: "Docker's disk: images, containers and volumes. Volumes can hold databases that exist nowhere else.",
        finds: &[(
            At("~/Library/Containers/com.docker.docker"),
            "docker system prune removes what no container uses. Add --volumes only if the data in them can go.",
        )],
    },
    Group {
        title: "Local AI models",
        safe: false,
        what: "Models downloaded to run on this Mac. Each can be downloaded again, but they are large.",
        finds: &[
            (At("~/.ollama/models"), "ollama list, then ollama rm the ones you no longer use."),
            (At("~/.lmstudio/models"), "Remove models in LM Studio."),
            (At("~/.cache/lm-studio/models"), "Remove models in LM Studio."),
        ],
    },
    Group {
        title: "Python environments",
        safe: false,
        what: "A project's own copy of Python and its packages. It can be made again from the project's requirements, but not packages that were added by hand.",
        finds: &[
            (named(".venv", &["bin"]), "Delete the folder, then recreate it from the project's requirements."),
            (named("venv", &["bin"]), "Delete the folder, then recreate it from the project's requirements."),
        ],
    },
    Group {
        title: "Unity editors",
        safe: false,
        what: "Installed versions of the Unity editor and their build modules. A project opens only in the version it was made with.",
        finds: &[(In("/Applications/Unity/Hub/Editor"), "Unity Hub, Installs: remove the versions and modules no project uses.")],
    },
    Group {
        title: "Xcode archives",
        safe: false,
        what: "Builds archived for distribution, with the symbols needed to read crash reports from them.",
        finds: &[(At("~/Library/Developer/Xcode/Archives"), "Xcode, Window, Organizer: delete archives of versions no longer in use.")],
    },
    Group {
        title: "iPhone and iPad backups",
        safe: false,
        what: "Backups of devices made on this Mac. Deleting one is final.",
        finds: &[(At("~/Library/Application Support/MobileSync/Backup"), "Finder, the device, Manage Backups.")],
    },
    Group {
        title: "Trash",
        safe: false,
        what: "What has been thrown away but not yet removed. Emptying the Trash is final.",
        finds: &[(At("~/.Trash"), "Finder, Empty Trash.")],
    },
];

/// A folder worth removing.
pub struct Found {
    pub group: &'static Group,
    pub how: &'static str,
    /// As people know it: without the data volume's own mount point.
    pub path: PathBuf,
    /// What removing it frees, not counting folders listed on their own.
    pub bytes: u64,
}

const DATA_VOLUME: &str = "/System/Volumes/Data";

struct Big {
    parent: Option<i64>,
    name: Vec<u8>,
    bytes: u64,
}

/// Every folder of at least `min` bytes that `GROUPS` knows, largest first.
/// Nothing is listed twice: a folder inside a safe one is part of it, and a
/// folder listed inside an unsafe one is taken off that one's size.
pub fn find(conn: &Connection, home: &Path, min: u64) -> Result<Vec<Found>> {
    let Some(root) = index::root(conn)? else { return Ok(Vec::new()) };
    // Every folder that matters is at least `min` bytes, and so are all the
    // folders around it, so these few thousand rows are all that is read.
    let mut big = HashMap::new();
    let mut stmt = conn.prepare("SELECT id, parent, name, total_bytes FROM dirs WHERE total_bytes >= ?1")?;
    let mut rows = stmt.query([min as i64])?;
    while let Some(row) = rows.next()? {
        big.insert(row.get::<_, i64>(0)?, Big { parent: row.get(1)?, name: row.get(2)?, bytes: row.get::<_, i64>(3)? as u64 });
    }
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for (&id, dir) in &big {
        if let Some(parent) = dir.parent {
            children.entry(parent).or_default().push(id);
        }
    }
    let no_children = Vec::new();
    let inside = |id: i64| children.get(&id).unwrap_or(&no_children);
    let holds_folder = |parent: i64, name: &str| -> Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM dirs WHERE parent = ?1 AND name = ?2)",
            params![parent, name.as_bytes()],
            |row| row.get(0),
        )?)
    };
    // The folder a fixed path names, if it is in the index and big enough.
    let at = |path: &str| -> Option<i64> {
        let path = match path.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(path),
        };
        // The data volume's folders are known by their paths under `/`.
        let rest = match path.strip_prefix(&root.name) {
            Ok(rest) => rest,
            Err(_) if root.name == DATA_VOLUME => path.strip_prefix("/").ok()?,
            Err(_) => return None,
        };
        let mut id = root.id;
        for part in rest.components() {
            id = *inside(id).iter().find(|&&child| big[&child].name == part.as_os_str().as_bytes())?;
        }
        Some(id)
    };

    // Folder id -> the entry that claims it.
    let mut claimed: HashMap<i64, (&'static Group, &'static str)> = HashMap::new();
    for group in GROUPS {
        for (find, how) in group.finds {
            let mut ids = Vec::new();
            match find {
                At(path) => ids.extend(at(path)),
                In(path) => ids.extend(at(path).iter().flat_map(|&id| inside(id))),
                InAny(tail) => {
                    for &id in big.keys() {
                        let mut up = Some(id);
                        let ends_so = tail.iter().rev().all(|part| {
                            let here = up.and_then(|id| big.get(&id));
                            up = here.and_then(|dir| dir.parent);
                            here.is_some_and(|dir| dir.name == part.as_bytes())
                        });
                        if ends_so {
                            ids.extend(inside(id));
                        }
                    }
                }
                Named { name, has, beside } => {
                    for (&id, dir) in &big {
                        let Some(parent) = dir.parent else { continue };
                        if dir.name != name.as_bytes() {
                            continue;
                        }
                        let mut holds = has.is_empty();
                        for child in *has {
                            holds = holds || holds_folder(id, child)?;
                        }
                        for sibling in *beside {
                            holds = holds && holds_folder(parent, sibling)?;
                        }
                        if holds {
                            ids.push(id);
                        }
                    }
                }
            }
            for id in ids {
                claimed.entry(id).or_insert((group, how));
            }
        }
    }

    let mut bytes: HashMap<i64, u64> = claimed.keys().map(|&id| (id, big[&id].bytes)).collect();
    let mut kept = Vec::new();
    for &id in claimed.keys() {
        let mut above = Vec::new(); // claimed folders this one is inside, nearest first
        let mut up = big[&id].parent;
        while let Some(parent) = up {
            if claimed.contains_key(&parent) {
                above.push(parent);
            }
            up = big[&parent].parent;
        }
        if above.iter().any(|outer| claimed[outer].0.safe) {
            continue;
        }
        if let Some(outer) = above.first() {
            *bytes.get_mut(outer).unwrap() -= big[&id].bytes;
        }
        kept.push(id);
    }

    let mut found = Vec::new();
    for id in kept {
        if bytes[&id] < min {
            continue;
        }
        let mut parts = Vec::new();
        let mut up = Some(id);
        while let Some(dir) = up.map(|id| &big[&id]) {
            parts.push(OsStr::from_bytes(&dir.name));
            up = dir.parent;
        }
        let path: PathBuf = parts.iter().rev().collect();
        let path = match path.strip_prefix(DATA_VOLUME) {
            Ok(rest) => Path::new("/").join(rest),
            Err(_) => path,
        };
        found.push(Found { group: claimed[&id].0, how: claimed[&id].1, path, bytes: bytes[&id] });
    }
    found.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    Ok(found)
}
