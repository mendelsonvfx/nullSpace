#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod time_tracking;
mod file_naming;
mod blend_thumbnail;
mod psd_thumbnail;
mod c4d_thumbnail;
mod updater;
mod nullconverter;
mod single_instance;
mod file_drag;
mod image_thumbnail;
mod media_preview;
mod media_tools;
mod exe_icon;
mod trash;

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use chrono::Utc;
use uuid::Uuid;
use scraper::{Html, Selector};
use sysinfo::{CpuRefreshKind, ProcessRefreshKind, System};
use lazy_static::lazy_static;
use parking_lot::Mutex;
use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode, DebounceEventResult};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Manager;
use regex;
use walkdir::WalkDir;

// Global state for file watcher
struct WatcherHandle {
    shutdown: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
    /// Folders it holds open: a folder move that touches them waits for the watcher to stop
    watched: Vec<PathBuf>,
    // To start it again after such a move
    app: tauri::AppHandle,
    project_path: String,
    auto_delete_backups: bool,
}

lazy_static! {
    static ref WATCHER_HANDLE: Mutex<Option<WatcherHandle>> = Mutex::new(None);
    /// Threads of stopped or replaced watchers that may still be closing their folders
    static ref RETIRING_WATCHERS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
}

// Embedded After Effects template
const TEMPLATE_AEP: &[u8] = include_bytes!("../templates/empty.aep");
// Embedded Blender setup script
const BLENDER_SETUP_PY: &str = include_str!("../templates/blender_setup.py");
// Embedded Cinema 4D setup script (run with c4dpy)
const C4D_SETUP_PY: &str = include_str!("../templates/c4d_setup.py");
// Embedded Substance Painter startup script (saves a new project under the RayHub version name)
const PAINTER_AUTOSAVE_PY: &str = include_str!("../templates/rayhub_painter_autosave.py");
// Embedded DaVinci Resolve menu scripts (Workspace → Scripts): written as context + common part + script body
const RESOLVE_COMMON_LUA: &str = include_str!("../templates/resolve_common.lua");
const RESOLVE_OPEN_PROJECT_LUA: &str = include_str!("../templates/resolve_open_project.lua");
const RESOLVE_SAVE_VERSION_LUA: &str = include_str!("../templates/resolve_save_version.lua");

// Window startup configuration for instant maximize on preferred monitor
#[derive(Debug, Serialize, Deserialize, Default)]
struct WindowStartupConfig {
    #[serde(rename = "autoMaximizeOnLaunch", default)]
    auto_maximize_on_launch: bool,
    #[serde(rename = "preferredMonitor", default)]
    preferred_monitor: usize,
    // For restoring position when auto-maximize is off
    x: Option<i32>,
    y: Option<i32>,
    width: Option<u32>,
    height: Option<u32>,
    #[serde(rename = "isMaximized", default)]
    is_maximized: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Project {
    id: String,
    name: String,
    description: String,
    path: String,
    #[serde(rename = "createdAt", alias = "created_at")]
    created_at: String,
    #[serde(rename = "updatedAt", alias = "updated_at")]
    updated_at: String,
    status: String,
    tags: Vec<String>,
    software: Vec<Software>,
    notes: Vec<Note>,
    #[serde(rename = "browserTabs", alias = "browser_tabs")]
    browser_tabs: Vec<BrowserTab>,
    links: Option<Vec<Link>>,
    thumbnail: Option<String>,
    #[serde(rename = "folderStructure", alias = "folder_structure")]
    folder_structure: Vec<FolderTemplate>,
    deadline: Option<String>,
    #[serde(rename = "clientId", alias = "client_id")]
    client_id: Option<String>,
    #[serde(rename = "isFavorite", alias = "is_favorite")]
    is_favorite: Option<bool>,
    #[serde(rename = "isPinned", alias = "is_pinned")]
    is_pinned: Option<bool>,
    cost: Option<f64>,
    currency: Option<String>,
    #[serde(rename = "paymentStatus", alias = "payment_status")]
    payment_status: Option<String>,
    #[serde(rename = "prepaymentAmount", alias = "prepayment_amount")]
    prepayment_amount: Option<f64>,
    #[serde(rename = "completedAt", alias = "completed_at")]
    completed_at: Option<String>,
    todos: Option<Vec<TodoItem>>,
    #[serde(rename = "hasScenes", alias = "has_scenes")]
    has_scenes: Option<bool>,
    #[serde(rename = "hasShots", alias = "has_shots")]
    has_shots: Option<bool>,
    scenes: Option<Vec<Scene>>,
    #[serde(rename = "currentSceneId", alias = "current_scene_id")]
    current_scene_id: Option<String>,
    shots: Option<Vec<Shot>>,
    #[serde(rename = "currentShotId", alias = "current_shot_id")]
    current_shot_id: Option<String>,
    category: Option<String>,
    #[serde(rename = "timeEntries", alias = "time_entries")]
    time_entries: Option<Vec<serde_json::Value>>,
    #[serde(rename = "totalMinutesSpent", alias = "total_minutes_spent")]
    total_minutes_spent: Option<u32>,
    #[serde(rename = "hourlyRate", alias = "hourly_rate")]
    hourly_rate: Option<f64>,
    #[serde(rename = "targetHourlyRate", alias = "target_hourly_rate")]
    target_hourly_rate: Option<f64>,
    #[serde(rename = "assetTags", alias = "asset_tags", skip_serializing_if = "Option::is_none")]
    asset_tags: Option<std::collections::HashMap<String, Vec<String>>>,
    #[serde(rename = "assetIcons", alias = "asset_icons", skip_serializing_if = "Option::is_none")]
    asset_icons: Option<std::collections::HashMap<String, String>>,
    #[serde(rename = "assetColors", alias = "asset_colors", skip_serializing_if = "Option::is_none")]
    asset_colors: Option<std::collections::HashMap<String, String>>,
    #[serde(rename = "composeSoftware", alias = "compose_software", skip_serializing_if = "Option::is_none")]
    compose_software: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
enum FolderItem {
    Simple(String),
    Nested {
        name: String,
        subfolders: Vec<FolderItem>,
    },
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct FolderTemplate {
    name: String,
    subfolders: Option<Vec<FolderItem>>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Software {
    name: String,
    #[serde(rename = "executablePath", alias = "executable_path")]
    executable_path: String,
    version: Option<String>,
    #[serde(default)]
    icon: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Note {
    id: String,
    content: String,
    #[serde(rename = "createdAt", alias = "created_at")]
    created_at: String,
    #[serde(rename = "updatedAt", alias = "updated_at", default = "default_updated_at")]
    updated_at: String,
}

// Default function for updated_at - uses created_at or current time
fn default_updated_at() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct BrowserTab {
    id: String,
    url: String,
    title: String,
    is_pinned: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Link {
    id: String,
    url: String,
    title: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct TaskAttachment {
    id: String,
    name: String,
    size: String,
    path: String,
    #[serde(rename = "fileType", skip_serializing_if = "Option::is_none")]
    file_type: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct TodoItem {
    id: String,
    text: String,
    completed: bool,
    #[serde(rename = "createdAt", skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<String>,
    #[serde(rename = "deadlineDate", skip_serializing_if = "Option::is_none")]
    deadline_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attachments: Option<Vec<TaskAttachment>>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Scene {
    id: String,
    number: u32, // 0 for Main, 1+ for SC001, SC002...
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>, // Path to preview image
    todos: Vec<TodoItem>,
    notes: Vec<Note>,
    #[serde(rename = "browserTabs")]
    browser_tabs: Vec<BrowserTab>,
    links: Vec<Link>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wip: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Shot {
    id: String,
    #[serde(rename = "sceneId", skip_serializing_if = "Option::is_none")]
    scene_id: Option<String>, // Optional: scene this shot belongs to (None in shots-only mode)
    number: u32,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<String>, // Path to preview image
    todos: Vec<TodoItem>,
    notes: Vec<Note>,
    #[serde(rename = "browserTabs")]
    browser_tabs: Vec<BrowserTab>,
    links: Vec<Link>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wip: Option<bool>,
}

// WAL (Write-Ahead Log) structures for crash recovery during rename operations
#[derive(Debug, Serialize, Deserialize, Clone)]
struct RenameWAL {
    operation_type: String, // "rename_shot" | "rename_scene" | "rename_shot_thumbnails" | "rename_scene_thumbnails"
    timestamp: String,
    project_path: String,
    operations: Vec<RenameOperation>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct RenameOperation {
    old_path: String,
    new_path: String,
    completed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct SceneFileCount {
    #[serde(rename = "versionFiles")]
    version_files: u32,
    thumbnails: u32,
}

#[derive(Clone, Serialize)]
struct RenameProgress {
    current: u32,
    total: u32,
}

#[derive(Debug, Deserialize)]
struct CreateProjectInput {
    name: String,
    description: String,
    path: String,
    software: Vec<String>,
    tags: Vec<String>,
    deadline: Option<String>,
    #[serde(rename = "clientId")]
    client_id: Option<String>,
    cost: Option<f64>,
    currency: Option<String>,
    #[serde(rename = "paymentStatus")]
    payment_status: Option<String>,
    #[serde(rename = "prepaymentAmount")]
    prepayment_amount: Option<f64>,
    #[serde(rename = "hasScenes")]
    has_scenes: Option<bool>,
    #[serde(rename = "hasShots")]
    has_shots: Option<bool>,
    category: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LaunchSoftwareInput {
    #[serde(rename = "projectPath")]
    project_path: String,
    #[serde(rename = "executablePath")]
    executable_path: String,
    software: String,
    #[serde(rename = "projectName")]
    project_name: String,
    #[serde(rename = "sceneName")]
    scene_name: Option<String>,
    #[serde(rename = "shotNumber")]
    shot_number: Option<u32>,
    #[serde(rename = "specialContext")]
    special_context: Option<String>,
    #[serde(rename = "assetName")]
    asset_name: Option<String>,
    // DaVinci Resolve project name, unique among nullSpace projects (computed by the frontend)
    #[serde(rename = "resolveProjectName")]
    resolve_project_name: Option<String>,
}

/// Every software folder a project can have (values of get_software_folder_name).
/// Used where all software folders are scanned: versions, outputs, file watcher, backup cleanup
const SOFTWARE_FOLDERS: [&str; 12] = [
    "Blender", "Houdini", "Maya", "AfterEffects", "Photoshop", "Cinema4D",
    "Substance", "UnrealEngine", "Unity", "ZBrush", "Marmoset", "DaVinci",
];

/// Software folders with per-scene structure, for scene/shot file operations (delete, rename, count).
/// DaVinci is left out: its folder is one shared media folder, and footage named like shot files
/// (renders dropped into DaVinci/Footage) must not be deleted or renamed with a shot
const SCENE_SOFTWARE_FOLDERS: [&str; 11] = [
    "Blender", "Houdini", "Maya", "AfterEffects", "Photoshop", "Cinema4D",
    "Substance", "UnrealEngine", "Unity", "ZBrush", "Marmoset",
];

/// Per-shot render/output subfolders of each software folder (shot delete and rename)
const SOFTWARE_RENDER_FOLDERS: [(&str, &[&str]); 6] = [
    ("Blender", &["Render/Preview", "Render/Final", "Render/Passes"]),
    ("Houdini", &["Render/Preview", "Render/Final", "Render/Passes"]),
    ("AfterEffects", &["Output/Preview", "Output/Final"]),
    ("UnrealEngine", &["Render/Preview", "Render/Final", "Render/Passes"]),
    ("Cinema4D", &["Render/Preview", "Render/Final", "Render/Passes"]),
    ("Substance", &["Render/Preview", "Render/Final", "Render/Passes"]),
];

fn get_software_folder_name(software: &str) -> &str {
    match software.to_lowercase().as_str() {
        "blender" => "Blender",
        "houdini" => "Houdini",
        "maya" => "Maya",
        "after-effects" | "after effects" => "AfterEffects",
        "photoshop" => "Photoshop",
        "cinema4d" | "cinema 4d" => "Cinema4D",
        "substance" | "substance painter" => "Substance",
        "unreal" | "unreal engine" => "UnrealEngine",
        "unity" => "Unity",
        "zbrush" => "ZBrush",
        "marmoset" | "marmoset toolbag" => "Marmoset",
        "davinci" | "davinci resolve" => "DaVinci",
        _ => software,
    }
}

/// Must match isValidProjectName in src/utils/fileNaming.ts
fn validate_project_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-') {
        return Err("Project name may contain only Latin letters, digits, spaces and hyphens".to_string());
    }
    Ok(())
}

fn read_project_metadata(project_path: &PathBuf) -> Result<Project, String> {
    let metadata_path = project_path.join(".project-metadata.json");
    let metadata_content = fs::read_to_string(&metadata_path)
        .map_err(|e| format!("Failed to read project metadata: {}", e))?;
    serde_json::from_str(&metadata_content)
        .map_err(|e| format!("Failed to parse project metadata: {}", e))
}

fn get_folder_template(software: &str, has_scenes: bool, _has_shots: bool) -> Vec<FolderItem> {
    match software.to_lowercase().as_str() {
        // Cinema 4D shares Blender's layout; it also looks for textures in tex/ next to the document
        "blender" | "cinema4d" | "cinema 4d" => vec![
            FolderItem::Nested {
                name: "Geo".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Export".to_string()),
                    FolderItem::Simple("Import".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Tex".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Export".to_string()),
                    FolderItem::Simple("Import".to_string()),
                    FolderItem::Simple("Plates".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Cache".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Temp".to_string()),
                    FolderItem::Simple("Sim".to_string()),
                    FolderItem::Simple("Bake".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Render".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Preview".to_string()),
                    FolderItem::Simple("Final".to_string()),
                ],
            },
        ],
        "houdini" => vec![
            FolderItem::Nested {
                name: "Geo".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Export".to_string()),
                    FolderItem::Simple("Import".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Tex".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Export".to_string()),
                    FolderItem::Simple("Import".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Cache".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Temp".to_string()),
                    FolderItem::Simple("Sim".to_string()),
                    FolderItem::Simple("Geo".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Render".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Preview".to_string()),
                    FolderItem::Simple("Final".to_string()),
                ],
            },
        ],
        "after-effects" | "after effects" => vec![
            FolderItem::Nested {
                name: "Footage".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Renders".to_string()),
                    FolderItem::Simple("Plates".to_string()),
                    FolderItem::Simple("Stock".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Assets".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Logos".to_string()),
                    FolderItem::Simple("Graphics".to_string()),
                    FolderItem::Simple("Audio".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Output".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Preview".to_string()),
                    FolderItem::Simple("Final".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Cache".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Temp".to_string()),
                ],
            },
        ],
        // One flat media folder for the whole project. Shot-based projects use DaVinci in Compose only:
        // no Output — renders and .drp versions go to _GlobalCompose. Projects without shots treat it as
        // regular software: versions and renders (Output) live in the DaVinci folder
        "davinci" | "davinci resolve" => {
            let mut folders = vec![
                FolderItem::Nested {
                    name: "Footage".to_string(),
                    subfolders: vec![
                        FolderItem::Simple("Renders".to_string()),
                        FolderItem::Simple("Plates".to_string()),
                        FolderItem::Simple("Stock".to_string()),
                    ],
                },
                FolderItem::Nested {
                    name: "Assets".to_string(),
                    subfolders: vec![
                        FolderItem::Simple("Logos".to_string()),
                        FolderItem::Simple("Graphics".to_string()),
                        FolderItem::Simple("Audio".to_string()),
                    ],
                },
            ];
            if !has_scenes {
                folders.push(FolderItem::Nested {
                    name: "Output".to_string(),
                    subfolders: vec![
                        FolderItem::Simple("Preview".to_string()),
                        FolderItem::Simple("Final".to_string()),
                    ],
                });
            }
            folders.push(FolderItem::Nested {
                name: "Cache".to_string(),
                subfolders: vec![FolderItem::Simple("Temp".to_string())],
            });
            folders
        }
        "photoshop" => vec![
            FolderItem::Nested {
                name: "Source".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Drafts".to_string()),
                    FolderItem::Simple("Final".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Assets".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Textures".to_string()),
                    FolderItem::Simple("Brushes".to_string()),
                    FolderItem::Simple("Patterns".to_string()),
                    FolderItem::Simple("Fonts".to_string()),
                ],
            },
            FolderItem::Simple("Export".to_string()),
        ],
        "maya" => vec![
            FolderItem::Simple("scenes".to_string()),
            FolderItem::Simple("images".to_string()),
            FolderItem::Simple("cache".to_string()),
            FolderItem::Simple("sourceimages".to_string()),
        ],
        // Substance Painter: meshes in, texture sets out (Tex/Export is also Painter's export path), Iray renders
        "substance" | "substance painter" => vec![
            FolderItem::Nested {
                name: "Geo".to_string(),
                subfolders: vec![FolderItem::Simple("Import".to_string())],
            },
            FolderItem::Nested {
                name: "Tex".to_string(),
                subfolders: vec![FolderItem::Simple("Export".to_string())],
            },
            FolderItem::Nested {
                name: "Render".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Preview".to_string()),
                    FolderItem::Simple("Final".to_string()),
                ],
            },
        ],
        // The UE project itself lives in UnrealEngine/_Project (created on first launch);
        // scene folders only hold exchange and render folders
        "unreal" | "unreal engine" => vec![
            FolderItem::Nested {
                name: "Geo".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Export".to_string()),
                    FolderItem::Simple("Import".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Tex".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Export".to_string()),
                    FolderItem::Simple("Import".to_string()),
                ],
            },
            FolderItem::Nested {
                name: "Render".to_string(),
                subfolders: vec![
                    FolderItem::Simple("Preview".to_string()),
                    FolderItem::Simple("Final".to_string()),
                ],
            },
        ],
        _ => vec![
            FolderItem::Simple("Assets".to_string()),
            FolderItem::Simple("Output".to_string()),
        ],
    }
}

fn create_folder_item(base_path: &PathBuf, item: &FolderItem) -> Result<(), String> {
    match item {
        FolderItem::Simple(name) => {
            let folder_path = base_path.join(name);
            fs::create_dir_all(&folder_path)
                .map_err(|e| format!("Failed to create folder {}: {}", name, e))?;
        }
        FolderItem::Nested { name, subfolders } => {
            let folder_path = base_path.join(name);
            fs::create_dir_all(&folder_path)
                .map_err(|e| format!("Failed to create folder {}: {}", name, e))?;

            for subfolder in subfolders {
                create_folder_item(&folder_path, subfolder)?;
            }
        }
    }
    Ok(())
}

#[tauri::command]
async fn create_project(input: CreateProjectInput) -> Result<Project, String> {
    validate_project_name(&input.name)?;
    let project_path = PathBuf::from(&input.path);
    fs::create_dir_all(&project_path)
        .map_err(|e| format!("Failed to create project directory: {}", e))?;

    let has_scenes = input.has_scenes.unwrap_or(false);

    for software in &input.software {
        let folder_name = get_software_folder_name(software);
        let software_path = project_path.join(folder_name);

        if has_scenes {
            // For projects with scenes: create only empty software folders
            // Full hierarchy will be created inside scene folders when scenes are added
            fs::create_dir_all(&software_path)
                .map_err(|e| format!("Failed to create software folder {}: {}", folder_name, e))?;
        } else {
            // For projects without scenes: create full folder hierarchy (flat structure)
            let software_folders = get_folder_template(
                software,
                false,
                input.has_shots.unwrap_or(false)
            );
            for folder_item in software_folders {
                create_folder_item(&software_path, &folder_item)?;
            }
        }
    }

    // Common folders
    // _GlobalCompose is created only when the user enables Compose (see create_global_compose_shot_folders)
    let common_folders = vec!["_GlobalReferences", "_GlobalAssets"];
    for folder in common_folders {
        fs::create_dir_all(project_path.join(folder))
            .map_err(|e| format!("Failed to create common folder {}: {}", folder, e))?;
    }

    let now = Utc::now().to_rfc3339();

    // Convert software names to Software objects
    let software_list: Vec<Software> = input.software.iter().map(|name| {
        Software {
            name: name.clone(),
            executable_path: String::new(), // Empty path, will be configured later
            version: None,
            icon: None,
        }
    }).collect();

    let project = Project {
        id: Uuid::new_v4().to_string(),
        name: input.name,
        description: input.description,
        path: input.path.clone(),
        created_at: now.clone(),
        updated_at: now,
        status: "active".to_string(),
        tags: input.tags,
        software: software_list,
        notes: vec![],
        browser_tabs: vec![],
        links: Some(vec![]),
        thumbnail: None,
        folder_structure: vec![],
        deadline: input.deadline,
        client_id: input.client_id,
        is_favorite: Some(false),
        is_pinned: Some(false),
        cost: input.cost,
        currency: input.currency,
        payment_status: input.payment_status,
        prepayment_amount: input.prepayment_amount,
        completed_at: None,
        todos: Some(vec![]),
        has_scenes: input.has_scenes,
        has_shots: input.has_shots,
        scenes: Some(vec![]),
        current_scene_id: None,
        shots: Some(vec![]),
        current_shot_id: None,
        category: input.category,
        time_entries: Some(vec![]),
        total_minutes_spent: Some(0),
        hourly_rate: None,
        target_hourly_rate: None,
        asset_tags: None,
        asset_icons: None,
        asset_colors: None,
        compose_software: None,
    };

    let metadata_path = project_path.join(".project-metadata.json");
    let json = serde_json::to_string_pretty(&project)
        .map_err(|e| format!("Failed to serialize project: {}", e))?;
    fs::write(metadata_path, json)
        .map_err(|e| format!("Failed to write metadata: {}", e))?;

    Ok(project)
}

#[tauri::command]
async fn add_software_to_project(project_path: String, software_name: String) -> Result<(), String> {
    let project_path_buf = PathBuf::from(&project_path);

    // Check if project exists
    if !project_path_buf.exists() {
        return Err("Project path does not exist".to_string());
    }

    // Read project metadata to get has_scenes and has_shots
    let metadata_path = project_path_buf.join(".project-metadata.json");
    let metadata_content = fs::read_to_string(&metadata_path)
        .map_err(|e| format!("Failed to read project metadata: {}", e))?;
    let project: Project = serde_json::from_str(&metadata_content)
        .map_err(|e| format!("Failed to parse project metadata: {}", e))?;

    let folder_name = get_software_folder_name(&software_name);
    let software_path = project_path_buf.join(folder_name);

    // Create software folders if they don't exist
    if !software_path.exists() {
        fs::create_dir_all(&software_path)
            .map_err(|e| format!("Failed to create software folder: {}", e))?;

        if project.has_scenes.unwrap_or(false) {
            // Scene-based project: create folder hierarchy inside each existing scene
            if let Some(scenes) = &project.scenes {
                let folders = get_folder_template(
                    &software_name,
                    true,
                    project.has_shots.unwrap_or(false)
                );
                for scene in scenes {
                    let scene_folder = file_naming::sanitize_folder_name(&scene.name);
                    let scene_path = software_path.join(&scene_folder);
                    for folder_item in &folders {
                        create_folder_item(&scene_path, folder_item)?;
                    }
                }
            }
        } else {
            // Flat project: create full hierarchy directly in software folder
            let software_folders = get_folder_template(
                &software_name,
                false,
                project.has_shots.unwrap_or(false)
            );
            for folder_item in software_folders {
                create_folder_item(&software_path, &folder_item)?;
            }
        }
    }

    Ok(())
}

/// Window that owns the shell's prompts while moving to the Recycle Bin (0 = no owner)
fn owner_hwnd(window: &tauri::Window) -> isize {
    #[cfg(windows)]
    {
        window.hwnd().map(|h| h.0 as isize).unwrap_or(0)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        0
    }
}

/// Moves user files to the Recycle Bin in one shell operation, off the async runtime threads.
/// Err(trash::CANCELLED) when the user declined a Windows prompt: the caller must change nothing.
/// The project watcher is released for the move (a folder it holds open can't go to the Recycle Bin)
async fn trash_paths(paths: Vec<PathBuf>, owner: isize) -> Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let moved = paths.clone();
        with_watcher_released(&moved, || trash::move_to_trash(paths, owner))
    })
        .await
        .map_err(|e| format!("Moving to the Recycle Bin failed: {}", e))?
        .map_err(String::from)
}

#[tauri::command]
async fn remove_software_from_project(window: tauri::Window, project_path: String, software_name: String) -> Result<(), String> {
    remove_software_folder(project_path, software_name, owner_hwnd(&window)).await
}

async fn remove_software_folder(project_path: String, software_name: String, owner: isize) -> Result<(), String> {
    let project_path_buf = PathBuf::from(&project_path);

    // Check if project exists
    if !project_path_buf.exists() {
        return Err("Project path does not exist".to_string());
    }

    // Get software folder name. An empty name would point at the project folder itself
    let folder_name = get_software_folder_name(&software_name);
    if folder_name.trim().is_empty() {
        return Err("Unknown software".to_string());
    }
    let software_path = project_path_buf.join(folder_name);

    // Move the software folder to the Recycle Bin; paths_inside refuses the project root itself
    let paths = trash::paths_inside(&project_path_buf, &[software_path])?;
    trash_paths(paths, owner).await?;

    Ok(())
}

/// Task attachments (copies inside the project's _attachments folder) to the Recycle Bin.
/// Anything outside that folder is refused, so a stale or edited path can't reach the user's originals
#[tauri::command]
async fn trash_attachments(window: tauri::Window, project_path: String, paths: Vec<String>) -> Result<usize, String> {
    trash_attachment_files(project_path, paths, owner_hwnd(&window)).await
}

async fn trash_attachment_files(project_path: String, paths: Vec<String>, owner: isize) -> Result<usize, String> {
    let attachments_dir = PathBuf::from(&project_path).join("_attachments");
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let paths = trash::paths_inside(&attachments_dir, &paths)?;
    trash_paths(paths, owner).await
}

#[tauri::command]
async fn load_projects(projects_dir: String) -> Result<Vec<Project>, String> {
    let base_path = PathBuf::from(&projects_dir);

    if !base_path.exists() {
        fs::create_dir_all(&base_path)
            .map_err(|e| format!("Failed to create projects directory: {}", e))?;
        return Ok(vec![]);
    }

    let mut projects = Vec::new();
    let entries = fs::read_dir(&base_path)
        .map_err(|e| format!("Failed to read projects directory: {}", e))?;

    for entry in entries {
        if let Ok(entry) = entry {
            let metadata_path = entry.path().join(".project-metadata.json");
            if metadata_path.exists() {
                // Check for and recover from incomplete WAL operations
                let project_path_str = entry.path().to_string_lossy().to_string();
                let _ = check_and_recover_wal(&project_path_str);

                if let Ok(content) = fs::read_to_string(&metadata_path) {
                    if let Ok(project) = serde_json::from_str::<Project>(&content) {
                        projects.push(project);
                    }
                }
            }
        }
    }

    projects.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(projects)
}

#[tauri::command]
/// Writes the project metadata; returns the `updated_at` it stamped so the frontend copy stays in sync
async fn update_project(project: Project) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let project_path = PathBuf::from(&project.path);
        let metadata_path = project_path.join(".project-metadata.json");
        let mut updated_project = project.clone();
        updated_project.updated_at = Utc::now().to_rfc3339();
        let json = serde_json::to_string_pretty(&updated_project)
            .map_err(|e| format!("Failed to serialize project: {}", e))?;
        fs::write(metadata_path, json)
            .map_err(|e| format!("Failed to write metadata: {}", e))?;
        Ok(updated_project.updated_at)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn rename_project_folder(old_path: String, new_path: String) -> Result<String, String> {
    let old = PathBuf::from(&old_path);
    let new_p = PathBuf::from(&new_path);

    // Folder name is the project name without spaces
    let folder_name = new_p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    validate_project_name(folder_name)?;

    if new_p.exists() {
        return Err(format!("Folder already exists: {}", new_path));
    }

    // The open project's watcher holds folders inside it: released for the rename
    tauri::async_runtime::spawn_blocking(move || {
        with_watcher_released(&[old.clone()], || fs::rename(&old, &new_p))
    })
    .await
    .map_err(|e| format!("Failed to rename project folder: {}", e))?
    .map_err(|e| format!("Failed to rename project folder: {}", e))?;

    Ok(new_path)
}

#[tauri::command]
async fn delete_project(window: tauri::Window, project_path: String) -> Result<(), String> {
    trash_project_folder(project_path, owner_hwnd(&window)).await
}

async fn trash_project_folder(project_path: String, owner: isize) -> Result<(), String> {
    let path = trash::normalize(Path::new(&project_path))?;
    // Already gone (deleted in Explorer): nothing to do, the app just forgets the project
    if !path.exists() {
        return Ok(());
    }
    // Only a nullSpace project folder: a wrong path must never take a whole drive or category with it
    if !path.join(".project-metadata.json").is_file() {
        return Err(format!("Not a nullSpace project folder: {}", path.display()));
    }
    trash_paths(vec![path], owner).await?;
    Ok(())
}

// Helper function to find hython.exe from houdinifx.exe path
fn find_hython_path(houdinifx_path: &str) -> Result<PathBuf, String> {
    let path = std::path::Path::new(houdinifx_path);
    let parent = path.parent()
        .ok_or("Failed to get parent directory of Houdini executable")?;

    let hython = parent.join("hython.exe");

    if hython.exists() {
        Ok(hython)
    } else {
        Err(format!("hython.exe not found in: {}", parent.display()))
    }
}

/// Install the RayHub autosave script into Substance Painter's python/startup folder.
/// Rewritten on every new-version launch so it always matches this RayHub build.
/// It only acts when Painter is started with RAYHUB_SPP_TARGET, so regular Painter launches are unaffected.
fn install_painter_autosave(exe_path: &str) -> Result<(), String> {
    let documents = dirs::document_dir().ok_or("Could not determine Documents directory")?;
    let exe_name = Path::new(exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    // "Adobe Substance 3D Painter.exe" (2021+) vs the older Allegorithmic "Substance Painter.exe"
    let prefs_dir = if exe_name.contains("adobe") {
        documents.join("Adobe").join("Adobe Substance 3D Painter")
    } else {
        documents.join("Allegorithmic").join("Substance Painter")
    };
    let startup_dir = prefs_dir.join("python").join("startup");
    fs::create_dir_all(&startup_dir)
        .map_err(|e| format!("Failed to create Painter startup folder: {}", e))?;
    fs::write(startup_dir.join("rayhub_painter_autosave.py"), PAINTER_AUTOSAVE_PY)
        .map_err(|e| format!("Failed to install Painter autosave script: {}", e))?;
    Ok(())
}

/// Create a new .c4d via c4dpy (Cinema 4D R23+), like Houdini via hython.
/// The script sets the render path for the shot and the frame range, then saves the document.
/// Blocking (waits up to 90 s) — call through spawn_blocking.
#[cfg(target_os = "windows")]
fn create_c4d_file(exe_path: &Path, file_path: &Path, shot_number: Option<u32>) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use std::time::Instant;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let c4dpy = exe_path.parent()
        .map(|dir| dir.join("c4dpy.exe"))
        .filter(|p| p.exists())
        .ok_or("c4dpy.exe not found next to Cinema 4D.exe — Cinema 4D R23 or newer (full version) is required")?;

    let templates_dir = dirs::document_dir()
        .ok_or("Could not determine Documents directory")?
        .join("nullSpace")
        .join("templates");
    fs::create_dir_all(&templates_dir)
        .map_err(|e| format!("Failed to create templates directory: {}", e))?;

    let script_path = templates_dir.join("c4d_setup.py");
    fs::write(&script_path, C4D_SETUP_PY)
        .map_err(|e| format!("Failed to write Cinema 4D setup script: {}", e))?;

    // Output goes to a file, not a pipe: an unread pipe can fill up and hang c4dpy
    let log_path = templates_dir.join("c4d_setup.log");
    let log_out = fs::File::create(&log_path)
        .map_err(|e| format!("Failed to create c4dpy log: {}", e))?;
    let log_err = log_out.try_clone()
        .map_err(|e| format!("Failed to create c4dpy log: {}", e))?;

    let mut cmd = Command::new(&c4dpy);
    cmd.arg(&script_path).arg(file_path);
    if let Some(shot) = shot_number {
        cmd.arg(format!("{:03}", shot));
    }
    let mut child = cmd
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to run c4dpy: {}", e))?;

    let file_ready = || fs::metadata(file_path).map_or(false, |m| m.len() > 0);
    let log_tail = || {
        fs::read_to_string(&log_path)
            .map(|log| {
                let lines: Vec<&str> = log.lines().collect();
                lines[lines.len().saturating_sub(8)..].join("\n")
            })
            .unwrap_or_default()
    };

    let timeout = Duration::from_secs(90);
    let started = Instant::now();
    let mut file_seen_at: Option<Instant> = None;

    let failure: Option<String> = loop {
        match child.try_wait() {
            // The saved file is what matters; some c4dpy builds return a non-zero code on shutdown
            Ok(Some(status)) => {
                if file_ready() {
                    if !status.success() {
                        println!("[C4D] c4dpy exited with {} but the file was saved", status);
                    }
                    break None;
                }
                break Some(format!(
                    "c4dpy failed to create the Cinema 4D file ({}). Log: {}\n{}",
                    status, log_path.display(), log_tail()
                ));
            }
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                break Some(format!("Failed to wait for c4dpy: {}", e));
            }
        }

        // File saved but c4dpy keeps running — give it a moment, then stop it (same as the Blender setup)
        if file_ready() {
            let seen = *file_seen_at.get_or_insert_with(Instant::now);
            if seen.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }

        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break Some(format!(
                "c4dpy did not finish in 90 s. It needs a Maxon license: sign in via Maxon App / Cinema 4D, or run c4dpy.exe once from a terminal to sign in. Log: {}",
                log_path.display()
            ));
        }

        std::thread::sleep(Duration::from_millis(500));
    };

    if let Some(error) = failure {
        // Don't leave a broken or partial .c4d behind — it would be listed as a version and opened next time
        let _ = fs::remove_file(file_path);
        return Err(error);
    }

    println!("[C4D] Created {}", file_path.display());
    Ok(())
}

/// Determine the correct Houdini file extension based on the executable name.
/// - hindie.exe / hindie.steam.exe -> .hiplc (Indie edition)
/// - happrentice.exe -> .hipnc (Apprentice/Non-Commercial edition)
/// - houdinifx.exe / houdinicore.exe / houdini.exe -> .hip (Commercial)
fn determine_houdini_extension(executable_path: &str) -> &'static str {
    let exe_name = std::path::Path::new(executable_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();

    if exe_name.contains("hindie") {
        ".hiplc"
    } else if exe_name.contains("happrentice") {
        ".hipnc"
    } else {
        ".hip"
    }
}

/// Houdini from Steam (Houdini Indie): Steam's app id file sits next to the exe
fn is_steam_build(executable_path: &str) -> bool {
    Path::new(executable_path).with_file_name("steam_appid.txt").exists()
}

fn is_steam_client(process_name: &str) -> bool {
    process_name.eq_ignore_ascii_case("steam.exe")
}

/// The Steam client is running: the PID Steam registers for this user belongs to a live steam.exe,
/// or (no registration, e.g. portable Steam) any steam.exe is running
#[cfg(target_os = "windows")]
fn steam_running() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let mut system = System::new();
    let registered = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Valve\Steam\ActiveProcess")
        .and_then(|key| key.get_value::<u32, _>("pid"))
        .ok()
        .filter(|&pid| pid != 0);
    if let Some(pid) = registered.map(sysinfo::Pid::from_u32) {
        if system.refresh_process_specifics(pid, ProcessRefreshKind::new()) && system.process(pid).map_or(false, |p| is_steam_client(p.name())) {
            return true;
        }
    }
    system.refresh_processes_specifics(ProcessRefreshKind::new());
    system.processes().values().any(|p| is_steam_client(p.name()))
}

/// Command that starts `program` (Houdini or its hython) with Houdini's environment: HOME/HFS so Houdini
/// finds the user prefs, and — for the Steam build with Steam running — Houdini's bin as the working
/// folder, as Steam itself starts it. Steam's app id file is found there, so Houdini runs as this process
/// instead of asking Steam to relaunch it: no Steam launch dialogs, and time tracking follows one process.
/// With Steam closed it's started as before, and the relaunch through Steam is what starts Steam.
#[cfg(target_os = "windows")]
fn houdini_command(program: &Path, houdini_exe: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let bin = Path::new(houdini_exe).parent();
    let hfs_path = bin.and_then(|p| p.parent()).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();

    // Major.minor from the install folder ("Houdini 20.0.653" -> "20.0") for HOUDINI_USER_PREF_DIR;
    // none for "Houdini Indie" (Steam) — HOME already points Houdini to Documents\houdiniX.Y
    let version = Path::new(&hfs_path)
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|name| {
            name.split(|c: char| !c.is_ascii_digit() && c != '.')
                .find_map(|part| {
                    let ver: Vec<&str> = part.split('.').collect();
                    (part.contains('.') && ver.len() >= 2).then(|| format!("{}.{}", ver[0], ver[1]))
                })
        });

    // HOME is critical - Houdini uses $HOME to find preferences on Windows
    let home_docs = format!("{}\\Documents", std::env::var("USERPROFILE").unwrap_or_default());

    let mut cmd = Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW).env("HOME", &home_docs);
    if !hfs_path.is_empty() {
        cmd.env("HFS", &hfs_path);
    }
    if let Some(ver) = &version {
        cmd.env("HOUDINI_USER_PREF_DIR", format!("{}\\houdini{}", home_docs, ver));
    }
    let direct = is_steam_build(houdini_exe) && steam_running();
    if let (true, Some(bin)) = (direct, bin) {
        cmd.current_dir(bin);
    }
    println!("[Houdini] {} HFS={} HOME={} pref_dir={:?} steam_direct={}",
        program.display(), hfs_path, home_docs, version, direct);
    cmd
}

/// Create a new .hip/.hiplc/.hipnc via hython. Blocking (waits up to 120 s) — call through spawn_blocking.
#[cfg(target_os = "windows")]
fn create_hip_file(hython: &Path, houdini_exe: &str, file_path: &Path) -> Result<(), String> {
    use std::process::Stdio;
    use std::time::Instant;

    let file_path_str = file_path.to_str()
        .ok_or("Invalid file path encoding")?
        .replace("\\", "/"); // Forward slashes — unambiguous in Python/Houdini on Windows

    let templates_dir = dirs::document_dir()
        .ok_or("Could not determine Documents directory")?
        .join("nullSpace")
        .join("templates");
    fs::create_dir_all(&templates_dir)
        .map_err(|e| format!("Failed to create templates directory: {}", e))?;
    let log_path = templates_dir.join("hython_create.log");
    let log_out = fs::File::create(&log_path)
        .map_err(|e| format!("Failed to create hython log: {}", e))?;
    let log_err = log_out.try_clone()
        .map_err(|e| format!("Failed to create hython log: {}", e))?;

    let mut child = houdini_command(hython, houdini_exe)
        .arg("-c")
        .arg(format!("import hou; hou.hipFile.save(r'{}')", file_path_str))
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err))
        .spawn()
        .map_err(|e| format!("Failed to execute hython: {}", e))?;

    let file_ready = || fs::metadata(file_path).map_or(false, |m| m.len() > 0);
    let log_tail = || {
        fs::read_to_string(&log_path)
            .map(|log| {
                let lines: Vec<&str> = log.lines().collect();
                lines[lines.len().saturating_sub(8)..].join("\n")
            })
            .unwrap_or_default()
    };

    let timeout = Duration::from_secs(120);
    let started = Instant::now();
    let failure: Option<String> = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if file_ready() {
                    break None;
                }
                break Some(format!("hython didn't create the Houdini file ({}). Log: {}\n{}", status, log_path.display(), log_tail()));
            }
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                break Some(format!("Failed to wait for hython: {}", e));
            }
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break Some(format!(
                "hython didn't finish in 120 s. Houdini Indie from Steam needs Steam running and signed in. Log: {}",
                log_path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    };

    if let Some(error) = failure {
        // A partial file would be listed as a version and opened next time; antivirus may hold it briefly
        for attempt in 0..3 {
            if !file_path.exists() || fs::remove_file(file_path).is_ok() {
                break;
            }
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        return Err(error);
    }
    println!("[Houdini] Created {}", file_path.display());
    Ok(())
}

#[derive(Serialize)]
struct LaunchResult {
    file_name: String,
    pid: u32,
    // What the user has to do in the DCC, shown as a notification (Substance Painter: File → New;
    // DaVinci Resolve: run the RayHub menu script)
    hint: Option<String>,
}

/// Find PID of a process that has a specific file open
#[cfg(target_os = "windows")]
fn find_process_with_file(_file_path: &str, process_name: &str) -> Option<u32> {
    use std::time::{SystemTime, UNIX_EPOCH};

    // Support multiple patterns separated by | (e.g., "houdin|hindie" for Houdini)
    let patterns: Vec<&str> = process_name.split('|').map(|s| s.trim()).collect();
    println!("[PID_SEARCH] Starting search for process matching patterns: {:?}", patterns);

    let mut system = System::new();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();

    // Check if this is Photoshop/After Effects (they use launcher processes)
    let is_adobe_software = patterns.iter().any(|p| p.contains("photoshop") || p.contains("afterfx"));

    // Wait up to 20 seconds for process to start (Houdini can be very slow)
    for attempt in 0..40 {
        std::thread::sleep(Duration::from_millis(500));
        // Names and start times only: refresh_all also re-read every command line and environment
        system.refresh_processes_specifics(ProcessRefreshKind::new());

        // Find newest process matching the name (started within last 60 seconds)
        let mut candidates: Vec<(u32, u64)> = Vec::new();

        for (pid, process) in system.processes() {
            let proc_name = process.name().to_lowercase();
            // Check if process name matches ANY of the patterns (Houdini's launcher/installer match "houdin" but aren't Houdini)
            if patterns.iter().any(|pattern| proc_name.contains(&pattern.to_lowercase()))
                && !time_tracking::is_houdini_tool_exe(&proc_name)
                && !time_tracking::is_nullspace_process(pid.as_u32(), &proc_name) {
                let start_time = process.start_time();
                // If process was started recently (within last 60 seconds for slow-starting apps like Houdini)
                // Use checked subtraction to avoid underflow if start_time > now
                if let Some(age) = now.checked_sub(start_time) {
                    if age < 60 {
                        candidates.push((pid.as_u32(), start_time));
                        println!("[PID_SEARCH] Found candidate: {} (PID: {}, started: {}s ago)",
                            process.name(), pid, age);
                    }
                } else if start_time.saturating_sub(now) < 5 {
                    // Process start time is in "future" but within 5 seconds (clock skew)
                    // This can happen due to timing differences between system clocks
                    candidates.push((pid.as_u32(), start_time));
                    println!("[PID_SEARCH] Found candidate: {} (PID: {}, future start time but within tolerance)",
                        process.name(), pid);
                } else {
                    // Too far in future, skip it
                    println!("[PID_SEARCH] Skipping process with future start time: {} ({}s in future)",
                        process.name(), start_time.saturating_sub(now));
                }
            }
        }

        // For Adobe software: prefer OLDER stable process over brand new launcher process
        // For others: prefer NEWEST process
        if let Some((pid, _start_time)) = if is_adobe_software {
            // Find oldest process that's at least 2 seconds old (to avoid launcher process)
            candidates.iter()
                .filter(|(_, st)| {
                    if let Some(age) = now.checked_sub(*st) {
                        age >= 2  // At least 2 seconds old
                    } else {
                        false
                    }
                })
                .min_by_key(|(_, st)| st)
                .or_else(|| candidates.iter().min_by_key(|(_, st)| st))  // Fallback to any process
        } else {
            candidates.iter().max_by_key(|(_, st)| st)
        } {
            println!("[PID_SEARCH] ✓ Selected {} process with PID: {}",
                if is_adobe_software { "stable" } else { "newest" }, pid);
            return Some(*pid);
        }

        println!("[PID_SEARCH] Attempt {}/40: No matching process found yet", attempt + 1);
    }

    println!("[PID_SEARCH] ✗ Failed to find process after 20 seconds");
    None
}

/// Unified software launcher configuration
#[cfg(target_os = "windows")]
struct SoftwareLaunchConfig {
    use_explorer: bool,      // Use explorer.exe to launch (e.g., Houdini)
    needs_pid_lookup: bool,  // Need to find real PID after launch
    process_name: &'static str,  // Process name to search for (e.g., "houdin", "afterfx")
}

#[cfg(target_os = "windows")]
impl SoftwareLaunchConfig {
    /// Get launch configuration based on file extension
    fn from_extension(ext: &str) -> Self {
        match ext {
            "hip" | "hiplc" | "hipnc" => SoftwareLaunchConfig {
                use_explorer: false, // Direct launch with HFS env variable
                needs_pid_lookup: true,
                process_name: "houdin|hindie|happrentice", // Matches houdinifx.exe, houdini.exe, hindie.steam.exe, happrentice.exe
            },
            "aep" => SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "afterfx", // Matches "AfterFX.exe"
            },
            "psd" | "psb" => SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "photoshop", // Matches "Photoshop.exe"
            },
            "uproject" => SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "unrealeditor|ue4editor", // UE5 "UnrealEditor.exe", UE4 "UE4Editor.exe"
            },
            "c4d" => SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "cinema 4d", // Matches "Cinema 4D.exe"
            },
            "spp" => SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                // "Adobe Substance 3D Painter.exe" / older "Substance Painter.exe" (plain "painter" would match other apps)
                process_name: "substance 3d painter|substance painter",
            },
            _ => SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: false,
                process_name: "",
            },
        }
    }

    /// Get launch configuration based on software name
    fn from_software_name(software: &str) -> Self {
        let software_lower = software.to_lowercase();
        if software_lower == "houdini" {
            SoftwareLaunchConfig {
                use_explorer: false, // Direct launch with HFS env variable
                needs_pid_lookup: true,
                process_name: "houdin|hindie|happrentice", // Matches houdinifx.exe, houdini.exe, hindie.steam.exe, happrentice.exe
            }
        } else if software_lower == "after effects" || software_lower == "after-effects" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "afterfx",
            }
        } else if software_lower == "photoshop" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "photoshop",
            }
        } else if software_lower == "blender" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "blender",
            }
        } else if software_lower == "unreal" || software_lower == "unreal engine" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "unrealeditor|ue4editor",
            }
        } else if software_lower == "cinema4d" || software_lower == "cinema 4d" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "cinema 4d",
            }
        } else if software_lower == "substance" || software_lower == "substance painter" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: "substance 3d painter|substance painter",
            }
        } else if software_lower == "davinci" || software_lower == "davinci resolve" {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: true,
                process_name: RESOLVE_PROCESS,
            }
        } else {
            SoftwareLaunchConfig {
                use_explorer: false,
                needs_pid_lookup: false,
                process_name: "",
            }
        }
    }

    /// Launch software with unified logic
    fn launch(&self, executable_path: &str, file_path: &str) -> Result<u32, String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        println!("[SoftwareLauncher] use_explorer: {}, needs_pid_lookup: {}, process_name: '{}'",
            self.use_explorer, self.needs_pid_lookup, self.process_name);

        let is_houdini = self.process_name.contains("houdin") || self.process_name.contains("hindie") || self.process_name.contains("happrentice");

        // Step 1: Spawn the process
        let mut child = if self.use_explorer {
            println!("[SoftwareLauncher] Launching via explorer.exe: {}", file_path);
            Command::new("explorer")
                .arg(file_path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Failed to open file via explorer: {}", e))?
        } else {
            // For Houdini: launch with proper environment variables for user preferences
            if is_houdini {
                println!("[SoftwareLauncher] Launching Houdini with env setup: {} {}", executable_path, file_path);
                houdini_command(Path::new(executable_path), executable_path)
                    .arg(file_path)
                    .spawn()
                    .map_err(|e| format!("Failed to launch Houdini: {}", e))?
            } else {
                println!("[SoftwareLauncher] Launching directly: {} {}", executable_path, file_path);
                Command::new(executable_path)
                    .arg(file_path)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| format!("Couldn't start {}: {}", executable_path, e))?
            }
        };

        let initial_pid = child.id();
        println!("[SoftwareLauncher] Initial PID from spawn: {}", initial_pid);

        // Houdini is the process just started. If it exits at once, it handed over to Steam (Steam build,
        // Steam closed) — the time-tracking session waits for the relaunched process (relaunch_wait_seconds),
        // so the launch doesn't block on a PID search while Steam shows its launch dialogs
        let exe_name = Path::new(executable_path).file_name().and_then(|n| n.to_str()).unwrap_or("");
        if is_houdini && !self.use_explorer && !time_tracking::is_houdini_tool_exe(exe_name) {
            let deadline = std::time::Instant::now() + Duration::from_millis(1500);
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        println!("[SoftwareLauncher] Houdini PID {} exited at once ({}): relaunch through Steam", initial_pid, status);
                        break;
                    }
                    Ok(None) if std::time::Instant::now() >= deadline => break,
                    Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                    Err(_) => break,
                }
            }
            println!("[SoftwareLauncher] ==> FINAL PID: {} (Houdini)", initial_pid);
            return Ok(initial_pid);
        }

        // Step 2: Find real PID if needed
        let final_pid = if self.needs_pid_lookup {
            println!("[SoftwareLauncher] Looking for real process: '{}'", self.process_name);
            match find_process_with_file(file_path, self.process_name) {
                Some(real_pid) => {
                    println!("[SoftwareLauncher] ✓ Found real PID: {} (initial was: {})", real_pid, initial_pid);
                    real_pid
                }
                None => {
                    println!("[SoftwareLauncher] ⚠ Failed to find real PID, using initial: {}", initial_pid);
                    initial_pid
                }
            }
        } else {
            println!("[SoftwareLauncher] No PID lookup needed, using initial PID: {}", initial_pid);
            initial_pid
        };

        println!("[SoftwareLauncher] ==> FINAL PID: {}", final_pid);
        Ok(final_pid)
    }

    /// Launch without a file, with extra arguments and environment variables (used when the DCC
    /// creates the file itself, e.g. Substance Painter). Same PID lookup as `launch`.
    fn launch_with(&self, executable_path: &str, args: &[String], envs: &[(&str, String)]) -> Result<u32, String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        let mut cmd = Command::new(executable_path);
        cmd.args(args).creation_flags(CREATE_NO_WINDOW);
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let child = cmd.spawn().map_err(|e| format!("Couldn't start {}: {}", executable_path, e))?;
        let initial_pid = child.id();

        let final_pid = if self.needs_pid_lookup {
            find_process_with_file("", self.process_name).unwrap_or(initial_pid)
        } else {
            initial_pid
        };
        println!("[SoftwareLauncher] launch_with ==> FINAL PID: {}", final_pid);
        Ok(final_pid)
    }
}

// ==================== Unreal Engine ====================

/// UE project name: UE accepts only letters, digits and underscores and needs a leading letter.
/// Capped at 20 chars (UE new-project wizard limit, also keeps deep UE paths shorter).
fn unreal_project_name(project_name: &str) -> String {
    let mut name: String = project_name.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if name.chars().next().map_or(true, |c| c.is_ascii_digit()) {
        name = format!("UE{}", name);
    }
    name.truncate(20);
    name
}

/// EngineAssociation for a new .uproject, derived from the editor executable.
/// Launcher installs use "5.4"-style values; source builds are registered by GUID, so they get "".
fn unreal_engine_association(exe_path: &Path) -> String {
    // exe -> Win64 -> Binaries -> Engine
    if let Some(engine_dir) = exe_path.ancestors().nth(3) {
        if let Ok(content) = fs::read_to_string(engine_dir.join("Build").join("Build.version")) {
            if let Ok(build) = serde_json::from_str::<serde_json::Value>(&content) {
                let is_source_build = build.get("IsLicenseeVersion")
                    .map(|v| v.as_i64().map(|n| n != 0).or_else(|| v.as_bool()).unwrap_or(false))
                    .unwrap_or(false);
                if is_source_build {
                    return String::new();
                }
                let major = build.get("MajorVersion").and_then(|v| v.as_i64());
                let minor = build.get("MinorVersion").and_then(|v| v.as_i64());
                if let (Some(major), Some(minor)) = (major, minor) {
                    return format!("{}.{}", major, minor);
                }
            }
        }
    }

    // Fallback: install folder named like "UE_5.4"
    for ancestor in exe_path.ancestors() {
        if let Some(version) = ancestor.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("UE_")) {
            let parts: Vec<&str> = version.split('.').collect();
            let is_number = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
            if parts.len() >= 2 && is_number(parts[0]) && is_number(parts[1]) {
                return format!("{}.{}", parts[0], parts[1]);
            }
        }
    }

    String::new()
}

/// Find an existing .uproject in UnrealEngine/_Project or one level deeper
/// (the UE wizard always creates a subfolder named after the project).
/// Prefers a root-level file, then one matching `preferred_name`, then the newest.
fn find_uproject(ue_dir: &Path, preferred_name: &str) -> Option<PathBuf> {
    let is_uproject = |p: &Path| p.is_file() && p.extension().map_or(false, |e| e.eq_ignore_ascii_case("uproject"));

    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
    for entry in fs::read_dir(ue_dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Ok(sub_entries) = fs::read_dir(&path) {
                for sub in sub_entries.flatten() {
                    let sub_path = sub.path();
                    if is_uproject(&sub_path) {
                        candidates.push((sub_path, false));
                    }
                }
            }
        } else if is_uproject(&path) {
            candidates.push((path, true));
        }
    }

    candidates
        .into_iter()
        .max_by_key(|(path, is_root)| {
            let name_matches = path.file_stem()
                .and_then(|s| s.to_str())
                .map_or(false, |s| s.eq_ignore_ascii_case(preferred_name));
            let modified = fs::metadata(path).and_then(|m| m.modified()).ok();
            (*is_root, name_matches, modified)
        })
        .map(|(path, _)| path)
}

/// Give a copied DefaultGame.ini its own ProjectID instead of the template's
fn replace_unreal_project_id(content: &str) -> String {
    let new_id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    let mut result = content
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("ProjectID=") {
                format!("ProjectID={}", new_id)
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n");
    if content.ends_with('\n') {
        result.push_str("\r\n");
    }
    result
}

/// Copy the Blank template's Config/ the way the UE wizard does:
/// skip TemplateDefs.ini, rename the template in .ini files, regenerate ProjectID
fn copy_unreal_template_config(src: &Path, dst: &Path, ue_name: &str) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("Failed to create {}: {}", dst.display(), e))?;

    let entries = fs::read_dir(src).map_err(|e| format!("Failed to read {}: {}", src.display(), e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());

        if path.is_dir() {
            copy_unreal_template_config(&path, &target, ue_name)?;
            continue;
        }

        let file_name = entry.file_name().to_string_lossy().to_string();
        if file_name.eq_ignore_ascii_case("TemplateDefs.ini") {
            continue;
        }

        let is_ini = path.extension().map_or(false, |e| e.eq_ignore_ascii_case("ini"));
        match fs::read_to_string(&path) {
            Ok(content) if is_ini => {
                let mut content = content.replace("TP_BlankBP", ue_name);
                if file_name.eq_ignore_ascii_case("DefaultGame.ini") {
                    content = replace_unreal_project_id(&content);
                }
                fs::write(&target, content)
                    .map_err(|e| format!("Failed to write {}: {}", target.display(), e))?;
            }
            // Non-ini or non-UTF-8 files are copied as-is
            _ => {
                fs::copy(&path, &target)
                    .map_err(|e| format!("Failed to copy {}: {}", path.display(), e))?;
            }
        }
    }
    Ok(())
}

/// Create a new UE project in `ue_dir` from the engine's Blank template (TP_BlankBP),
/// falling back to a minimal project when the template is missing or unreadable
fn create_unreal_project(ue_dir: &Path, project_name: &str, exe_path: &Path) -> Result<PathBuf, String> {
    let ue_name = unreal_project_name(project_name);

    if !ue_dir.to_string_lossy().is_ascii() {
        println!("[Unreal] Warning: project path contains non-ASCII characters, some UE tools may fail: {}", ue_dir.display());
    }

    fs::create_dir_all(ue_dir.join("Content"))
        .map_err(|e| format!("Failed to create Content folder: {}", e))?;

    let config_dir = ue_dir.join("Config");
    let mut uproject = serde_json::json!({
        "FileVersion": 3,
        "EngineAssociation": "",
        "Category": "",
        "Description": "",
        "Plugins": []
    });

    // exe -> Win64 -> Binaries -> Engine -> <install>/Templates/TP_BlankBP
    let template_dir = exe_path.ancestors().nth(4).map(|install| install.join("Templates").join("TP_BlankBP"));
    let mut used_template = false;
    match template_dir {
        Some(template) if template.is_dir() => {
            match copy_unreal_template_config(&template.join("Config"), &config_dir, &ue_name) {
                Ok(()) => {
                    used_template = true;
                    if let Ok(content) = fs::read_to_string(template.join("TP_BlankBP.uproject")) {
                        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                            if value.is_object() {
                                uproject = value;
                            }
                        }
                    }
                }
                Err(e) => {
                    println!("[Unreal] Failed to copy Blank template config, creating minimal project: {}", e);
                    let _ = fs::remove_dir_all(&config_dir);
                }
            }
        }
        _ => println!("[Unreal] Blank template not found next to {}, creating minimal project", exe_path.display()),
    }

    if !used_template {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create Config folder: {}", e))?;
    }

    uproject["EngineAssociation"] = serde_json::Value::String(unreal_engine_association(exe_path));

    let uproject_path = ue_dir.join(format!("{}.uproject", ue_name));
    let json = serde_json::to_string_pretty(&uproject)
        .map_err(|e| format!("Failed to serialize .uproject: {}", e))?;
    fs::write(&uproject_path, json)
        .map_err(|e| format!("Failed to write .uproject: {}", e))?;

    println!("[Unreal] Created project {} (template: {})", uproject_path.display(), used_template);
    Ok(uproject_path)
}

/// Unreal Engine launch: open the single UE project in UnrealEngine/_Project, creating it on first launch
fn launch_unreal(project_path: &Path, input: &LaunchSoftwareInput) -> Result<LaunchResult, String> {
    let exe_path = Path::new(&input.executable_path);
    let exe_name = exe_path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
    if !exe_name.contains("editor") || exe_name.contains("-cmd") {
        return Err("Select UnrealEditor.exe in Settings → Software (not the Epic Games Launcher or UnrealEditor-Cmd)".to_string());
    }

    let ue_dir = project_path.join(get_software_folder_name("unreal")).join("_Project");
    let ue_name = unreal_project_name(&input.project_name);

    let uproject_path = match find_uproject(&ue_dir, &ue_name) {
        Some(existing) => existing,
        None => {
            let existed_before = ue_dir.exists();
            match create_unreal_project(&ue_dir, &input.project_name, exe_path) {
                Ok(created) => created,
                Err(e) => {
                    // Don't leave a half-built project behind — the next launch starts clean
                    if !existed_before {
                        let _ = fs::remove_dir_all(&ue_dir);
                    }
                    return Err(format!("Failed to create Unreal Engine project: {}", e));
                }
            }
        }
    };

    let file_name = uproject_path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let uproject_str = uproject_path.to_str().ok_or("Invalid project path encoding")?;

    #[cfg(target_os = "windows")]
    {
        let launcher = SoftwareLaunchConfig::from_software_name(&input.software);
        let pid = launcher.launch(&input.executable_path, uproject_str)?;
        return Ok(LaunchResult { file_name, pid, hint: None });
    }

    #[cfg(not(target_os = "windows"))]
    {
        let child = Command::new(&input.executable_path)
            .arg(uproject_str)
            .spawn()
            .map_err(|e| format!("Failed to launch Unreal Engine: {}", e))?;
        return Ok(LaunchResult { file_name, pid: child.id(), hint: None });
    }
}

#[cfg(test)]
mod unreal_tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rayhub_ue_test_{}_{}", name, uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn project_name_is_sanitized_for_ue() {
        assert_eq!(unreal_project_name("Promo Cut"), "PromoCut");
        assert_eq!(unreal_project_name("2024 Promo-Cut"), "UE2024PromoCut");
        assert_eq!(unreal_project_name(""), "UE");
        assert_eq!(unreal_project_name("A Very Long Project Name Here"), "AVeryLongProjectName");
    }

    #[test]
    fn engine_association_from_build_version() {
        let root = temp_dir("assoc");
        let exe = root.join("UE_Custom").join("Engine").join("Binaries").join("Win64").join("UnrealEditor.exe");
        fs::create_dir_all(root.join("UE_Custom/Engine/Build")).unwrap();

        fs::write(root.join("UE_Custom/Engine/Build/Build.version"), r#"{"MajorVersion":5,"MinorVersion":4,"IsLicenseeVersion":0}"#).unwrap();
        assert_eq!(unreal_engine_association(&exe), "5.4");

        // Source builds are registered by GUID, not version
        fs::write(root.join("UE_Custom/Engine/Build/Build.version"), r#"{"MajorVersion":5,"MinorVersion":4,"IsLicenseeVersion":1}"#).unwrap();
        assert_eq!(unreal_engine_association(&exe), "");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn engine_association_from_install_folder_name() {
        let exe = PathBuf::from(r"C:\NoSuchDir\Epic Games\UE_5.3\Engine\Binaries\Win64\UnrealEditor.exe");
        assert_eq!(unreal_engine_association(&exe), "5.3");
        let exe = PathBuf::from(r"C:\NoSuchDir\MyEngine\Engine\Binaries\Win64\UnrealEditor.exe");
        assert_eq!(unreal_engine_association(&exe), "");
    }

    #[test]
    fn project_id_is_regenerated() {
        let original = "[/Script/EngineSettings.GeneralProjectSettings]\r\nProjectID=0123456789ABCDEF0123456789ABCDEF\r\n";
        let replaced = replace_unreal_project_id(original);
        assert!(!replaced.contains("0123456789ABCDEF0123456789ABCDEF"));
        let id_line = replaced.lines().find(|l| l.starts_with("ProjectID=")).unwrap();
        assert_eq!(id_line.len(), "ProjectID=".len() + 32);
        assert!(replaced.ends_with("\r\n"));
    }

    #[test]
    fn find_uproject_prefers_root_then_name() {
        let dir = temp_dir("find");
        assert!(find_uproject(&dir, "Promo").is_none());

        // Project created via the UE wizard lands in a subfolder
        fs::create_dir_all(dir.join("Manual")).unwrap();
        fs::write(dir.join("Manual/Manual.uproject"), "{}").unwrap();
        assert_eq!(find_uproject(&dir, "Promo").unwrap(), dir.join("Manual/Manual.uproject"));

        // Root-level file (e.g. kept old name after a RayHub rename) wins
        fs::write(dir.join("OldName.uproject"), "{}").unwrap();
        assert_eq!(find_uproject(&dir, "Promo").unwrap(), dir.join("OldName.uproject"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn creates_project_from_blank_template() {
        let root = temp_dir("template");
        let exe = root.join("UE_5.4/Engine/Binaries/Win64/UnrealEditor.exe");
        let template = root.join("UE_5.4/Templates/TP_BlankBP");
        fs::create_dir_all(template.join("Config")).unwrap();
        fs::write(template.join("TP_BlankBP.uproject"), r#"{"FileVersion":3,"EngineAssociation":"","Plugins":[{"Name":"ModelingToolsEditorMode","Enabled":true}]}"#).unwrap();
        fs::write(template.join("Config/DefaultEngine.ini"), "+ActiveGameNameRedirects=(OldGameName=\"/Script/TP_BlankBP\",NewGameName=\"/Script/TP_BlankBP\")\r\n").unwrap();
        fs::write(template.join("Config/DefaultGame.ini"), "ProjectID=0123456789ABCDEF0123456789ABCDEF\r\n").unwrap();
        fs::write(template.join("Config/TemplateDefs.ini"), "LocalizedDisplayNames=Blank\r\n").unwrap();

        let ue_dir = root.join("Project/UnrealEngine/_Project");
        let uproject = create_unreal_project(&ue_dir, "Promo Cut", &exe).unwrap();

        assert_eq!(uproject, ue_dir.join("PromoCut.uproject"));
        assert!(ue_dir.join("Content").is_dir());
        assert!(!ue_dir.join("Config/TemplateDefs.ini").exists());
        let engine_ini = fs::read_to_string(ue_dir.join("Config/DefaultEngine.ini")).unwrap();
        assert!(!engine_ini.contains("TP_BlankBP") && engine_ini.contains("/Script/PromoCut"));
        let game_ini = fs::read_to_string(ue_dir.join("Config/DefaultGame.ini")).unwrap();
        assert!(!game_ini.contains("0123456789ABCDEF0123456789ABCDEF"));

        let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&uproject).unwrap()).unwrap();
        assert_eq!(json["EngineAssociation"], "5.4");
        assert_eq!(json["Plugins"][0]["Name"], "ModelingToolsEditorMode");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn creates_minimal_project_without_template() {
        let root = temp_dir("minimal");
        let exe = root.join("NoTemplate/Engine/Binaries/Win64/UnrealEditor.exe");
        let ue_dir = root.join("Project/UnrealEngine/_Project");
        let uproject = create_unreal_project(&ue_dir, "Shot", &exe).unwrap();

        assert!(ue_dir.join("Content").is_dir() && ue_dir.join("Config").is_dir());
        let json: serde_json::Value = serde_json::from_str(&fs::read_to_string(&uproject).unwrap()).unwrap();
        assert_eq!(json["FileVersion"], 3);

        let _ = fs::remove_dir_all(&root);
    }
}

// ==================== DaVinci Resolve ====================

/// Resolve's main process. With ".exe" so other processes with "resolve" in the name don't match
const RESOLVE_PROCESS: &str = "resolve.exe";
#[cfg(not(target_os = "windows"))]
const RESOLVE_WINDOWS_ONLY: &str = "DaVinci Resolve integration is Windows-only";

/// What the nullSpace menu scripts in Resolve act on. Baked into the scripts on every launch: Resolve runs
/// as a single instance, so environment variables would only reach the first launch
struct ResolveContext {
    // Resolve project name first, then names it had before (nullSpace renames), newest first
    project_names: Vec<String>,
    version_dir: PathBuf,
    base_name: String,
    next_version: u32,
    render_dir: Option<PathBuf>,
    import_drp: Option<PathBuf>,
}

/// Lua long-bracket string literal ([==[...]==]): backslashes and quotes need no escaping.
/// The level grows until the closing bracket can't occur inside the value
fn lua_long_string(value: &str) -> String {
    let mut level = 2;
    loop {
        let eq = "=".repeat(level);
        // value + "]" also catches a value ending in "]==", which would close the string early
        if !format!("{}]", value).contains(&format!("]{}]", eq)) {
            return format!("[{}[{}]{}]", eq, value, eq);
        }
        level += 1;
    }
}

fn resolve_context_lua(ctx: &ResolveContext) -> String {
    let path = |p: Option<&PathBuf>| p.map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
    let names: Vec<String> = ctx.project_names.iter().map(|n| lua_long_string(n)).collect();
    format!(
        "local ctx = {{\n  project_names = {{ {} }},\n  version_dir = {},\n  base_name = {},\n  next_version = {},\n  render_dir = {},\n  import_drp = {},\n}}",
        names.join(", "),
        lua_long_string(&ctx.version_dir.to_string_lossy()),
        lua_long_string(&ctx.base_name),
        ctx.next_version,
        lua_long_string(&path(ctx.render_dir.as_ref())),
        lua_long_string(&path(ctx.import_drp.as_ref())),
    )
}

/// Remembered Resolve project names of a nullSpace project, newest first
const RESOLVE_NAMES_FILE: &str = ".davinci-resolve.json";
const RESOLVE_NAMES_KEPT: usize = 10;

#[derive(Serialize, Deserialize, Default)]
struct ResolveNames {
    names: Vec<String>,
}

/// Resolve project names to look up: the wanted name first, then earlier ones from the project's history.
/// The menu script finds the project under any of them and renames it, so renaming the nullSpace project
/// (or a name getting a category suffix) keeps the work. The wanted name is recorded for next time
fn resolve_project_names(project_path: &Path, wanted: Option<&str>) -> Result<Vec<String>, String> {
    let wanted = match wanted.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => name.to_string(),
        None => read_project_metadata(&project_path.to_path_buf())?.name,
    };
    let file = project_path.join(RESOLVE_NAMES_FILE);
    let history: ResolveNames = fs::read_to_string(&file).ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let mut names = vec![wanted];
    for name in history.names {
        if !names.contains(&name) && names.len() < RESOLVE_NAMES_KEPT {
            names.push(name);
        }
    }
    let json = serde_json::to_string_pretty(&ResolveNames { names: names.clone() })
        .map_err(|e| format!("Failed to serialize Resolve project names: {}", e))?;
    fs::write(&file, json).map_err(|e| format!("Failed to save Resolve project names: {}", e))?;
    Ok(names)
}

/// Next free .drp version number for a base name. Compares with the "_v" separator so asset CAR
/// doesn't pick up CARBON's versions
fn next_drp_version(dir: &Path, base_name: &str) -> u32 {
    let prefix = format!("{}_v", base_name);
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(&prefix) && n.to_lowercase().ends_with(".drp"))
        .filter_map(|n| file_naming::FileNameComponents::extract_version(&n))
        .max()
        .unwrap_or(0)
        + 1
}

/// Per-user scripts folder: scripts here appear in Resolve under Workspace → Scripts on every page
fn resolve_scripts_dir() -> Result<PathBuf, String> {
    let roaming = dirs::config_dir().ok_or("Could not determine the AppData folder")?;
    Ok(roaming.join("Blackmagic Design").join("DaVinci Resolve").join("Support")
        .join("Fusion").join("Scripts").join("Utility"))
}

/// Write both menu scripts with the context baked in. Rewritten on every launch, so the menu always acts on
/// the context of the last RayHub button press. Paths go through Rust, so a non-Latin profile path is fine
fn install_resolve_scripts(ctx: &ResolveContext) -> Result<(), String> {
    let dir = resolve_scripts_dir()?;
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create Resolve scripts folder: {}", e))?;
    let context = resolve_context_lua(ctx);
    for (file, template) in [
        ("nullSpace - Open Project.lua", RESOLVE_OPEN_PROJECT_LUA),
        ("nullSpace - Save Version.lua", RESOLVE_SAVE_VERSION_LUA),
    ] {
        // UTF-8 without BOM: Lua doesn't accept a BOM
        fs::write(dir.join(file), format!("{}\n\n{}\n{}", context, RESOLVE_COMMON_LUA, template))
            .map_err(|e| format!("Failed to install Resolve script {}: {}", file, e))?;
    }
    Ok(())
}

fn resolve_hint(ctx: &ResolveContext) -> String {
    if ctx.import_drp.is_some() {
        "In Resolve (with any project open): Workspace → Scripts → nullSpace - Open Project imports this version as a separate project".to_string()
    } else {
        "In Resolve (with any project open): Workspace → Scripts → nullSpace - Open Project. Save versions with nullSpace - Save Version".to_string()
    }
}

/// Install the menu scripts and start Resolve, or bring the running one to the front.
/// Blocks for up to 20 s while looking up the PID — call off the async runtime
#[cfg(target_os = "windows")]
fn launch_resolve(exe_path: &str, ctx: &ResolveContext, file_name: String) -> Result<LaunchResult, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let exe_name = Path::new(exe_path).file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
    if exe_name != RESOLVE_PROCESS {
        return Err("Select Resolve.exe from the DaVinci Resolve install folder in Settings → Software".to_string());
    }
    install_resolve_scripts(ctx)?;

    // Resolve is single-instance: a second Resolve.exe only brings the open window to the front and exits,
    // and the regular PID lookup skips processes older than 60 s — track the running process instead
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessRefreshKind::new());
    let running = system.processes().iter()
        .filter(|(_, p)| p.name().to_lowercase() == RESOLVE_PROCESS)
        .min_by_key(|(_, p)| p.start_time())
        .map(|(pid, _)| pid.as_u32());

    let pid = match running {
        Some(pid) => {
            Command::new(exe_path)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Failed to launch DaVinci Resolve: {}", e))?;
            pid
        }
        None => SoftwareLaunchConfig::from_software_name("davinci").launch_with(exe_path, &[], &[])?,
    };
    Ok(LaunchResult { file_name, pid, hint: Some(resolve_hint(ctx)) })
}

/// Folders of Compose-only software (Compose exists only in shot-based projects): its flat media folder
/// from the template, without Output, and `_GlobalCompose/Output/{Preview,Final}` for whole-project renders.
/// Existing folders are kept. Returns the Preview render folder
fn setup_compose_only_folders(project_path: &Path, software: &str) -> Result<PathBuf, String> {
    let software_path = project_path.join(get_software_folder_name(software));
    for item in get_folder_template(software, true, true) {
        create_folder_item(&software_path, &item)?;
    }
    let output = project_path.join("_GlobalCompose").join("Output");
    for sub in ["Preview", "Final"] {
        fs::create_dir_all(output.join(sub))
            .map_err(|e| format!("Failed to create compose output folder: {}", e))?;
    }
    Ok(output.join("Preview"))
}

/// Launch button: one Resolve project for the whole nullSpace project. Resolve never opens a file — the
/// project lives in Resolve's database; versions are .drp snapshots saved by the "nullSpace - Save Version"
/// menu script. Shot-based projects run it from Compose only (versions and renders in _GlobalCompose);
/// projects without shots use it as regular software (versions and renders in the DaVinci folder)
async fn launch_davinci(project_path: &Path, input: &LaunchSoftwareInput) -> Result<LaunchResult, String> {
    let is_compose = matches!(
        input.special_context.as_deref().map(|c| c.to_lowercase()).as_deref(),
        Some("comp") | Some("compose")
    );
    let project_base = file_naming::sanitize_folder_name(&input.project_name);

    // Both branches also restore the DaVinci folder if it's missing (chosen earlier or deleted by hand)
    let (version_dir, base_name, render_dir) = if is_compose {
        let render_dir = setup_compose_only_folders(project_path, "davinci")?;
        // Same base name as other Compose software without a scene (PROJECT_COMP)
        (project_path.join("_GlobalCompose"), format!("{}_COMP", project_base), render_dir)
    } else {
        let project = read_project_metadata(&project_path.to_path_buf())?;
        if project.has_scenes.unwrap_or(false) || project.has_shots.unwrap_or(false) {
            return Err("In shot-based projects DaVinci Resolve runs from Compose".to_string());
        }
        let software_path = project_path.join(get_software_folder_name("davinci"));
        for item in get_folder_template("davinci", false, false) {
            create_folder_item(&software_path, &item)?;
        }
        // Same base name as other software in a project without scenes (PROJECT)
        let render_dir = software_path.join("Output").join("Preview");
        (software_path, project_base, render_dir)
    };

    let project_names = resolve_project_names(project_path, input.resolve_project_name.as_deref())?;
    let next_version = next_drp_version(&version_dir, &base_name);
    let file_name = format!("{}_v{:03}.drp", base_name, next_version);

    let ctx = ResolveContext {
        project_names,
        version_dir,
        base_name,
        next_version,
        render_dir: Some(render_dir),
        import_drp: None,
    };

    #[cfg(target_os = "windows")]
    {
        let exe = input.executable_path.clone();
        return tauri::async_runtime::spawn_blocking(move || launch_resolve(&exe, &ctx, file_name))
            .await
            .map_err(|e| format!("DaVinci Resolve launch task failed: {}", e))?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (ctx, file_name);
        Err(RESOLVE_WINDOWS_ONLY.to_string())
    }
}

/// Double-click on a .drp version: the "nullSpace - Open Project" menu script imports it as a separate
/// Resolve project. Passing the .drp to Resolve.exe isn't supported, and the system file association
/// would import it under the project name stored inside, outside the nullSpace Project Manager folder
#[tauri::command]
async fn open_resolve_version(
    executable_path: String,
    drp_path: String,
    project_path: String,
    resolve_project_name: Option<String>,
) -> Result<LaunchResult, String> {
    ensure_executable(&executable_path)?;
    let drp = PathBuf::from(&drp_path);
    let file_name = drp.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    let stem = drp.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    // PROMOCUT_COMP_v003 → PROMOCUT_COMP
    let base_name = stem.rfind("_v").map(|i| &stem[..i]).unwrap_or(stem).to_string();
    let version_dir = drp.parent().ok_or("Invalid version path")?.to_path_buf();
    let project_names = resolve_project_names(Path::new(&project_path), resolve_project_name.as_deref())?;

    let ctx = ResolveContext {
        project_names,
        next_version: next_drp_version(&version_dir, &base_name),
        version_dir,
        base_name,
        render_dir: None,
        import_drp: Some(drp),
    };

    #[cfg(target_os = "windows")]
    {
        return tauri::async_runtime::spawn_blocking(move || launch_resolve(&executable_path, &ctx, file_name))
            .await
            .map_err(|e| format!("DaVinci Resolve launch task failed: {}", e))?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = (executable_path, ctx, file_name);
        Err(RESOLVE_WINDOWS_ONLY.to_string())
    }
}

#[cfg(test)]
mod houdini_launch_tests {
    use super::*;

    #[test]
    fn steam_build_is_detected_by_the_app_id_file() {
        let dir = std::env::temp_dir().join(format!("nullspace_houdini_test_{}", std::process::id()));
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("hindie.steam.exe");
        let exe = exe.to_str().unwrap();
        assert!(!is_steam_build(exe));
        fs::write(bin.join("steam_appid.txt"), "0").unwrap();
        assert!(is_steam_build(exe));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn steam_client_is_steam_exe_only() {
        assert!(is_steam_client("steam.exe"));
        assert!(is_steam_client("Steam.exe"));
        assert!(!is_steam_client("steamwebhelper.exe"));
        assert!(!is_steam_client("SteamService.exe"));
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    #[test]
    fn long_string_needs_no_escaping() {
        assert_eq!(lua_long_string(r#"E:\Work\"A"\B"#), r#"[==[E:\Work\"A"\B]==]"#);
        assert_eq!(lua_long_string(""), "[==[]==]");
        // The closing bracket inside the value, or a value ending in "]==", bumps the level
        assert_eq!(lua_long_string("a]==]b"), "[===[a]==]b]===]");
        assert_eq!(lua_long_string("a]=="), "[===[a]==]===]");
    }

    #[test]
    fn next_version_ignores_other_bases_and_extensions() {
        let dir = std::env::temp_dir().join(format!("rayhub_drp_test_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(next_drp_version(&dir, "P_ASSET_CAR"), 1);
        for f in ["P_ASSET_CAR_v001.drp", "P_ASSET_CAR_v002.drp", "P_ASSET_CARBON_v007.drp", "P_ASSET_CAR_v009.blend"] {
            fs::write(dir.join(f), b"").unwrap();
        }
        assert_eq!(next_drp_version(&dir, "P_ASSET_CAR"), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_block_comes_first_without_bom() {
        let ctx = ResolveContext {
            project_names: vec!["Promo Cut (Clients)".to_string(), "Promo Cut".to_string()],
            version_dir: PathBuf::from(r"E:\Work\Promo Cut\_GlobalCompose"),
            base_name: "PROMOCUT_COMP".to_string(),
            next_version: 3,
            render_dir: None,
            import_drp: None,
        };
        let lua = resolve_context_lua(&ctx);
        assert!(lua.starts_with("local ctx = {"));
        assert!(lua.contains("project_names = { [==[Promo Cut (Clients)]==], [==[Promo Cut]==] },"));
        assert!(lua.contains(r"version_dir = [==[E:\Work\Promo Cut\_GlobalCompose]==],"));
        assert!(lua.contains("next_version = 3,") && lua.contains("render_dir = [==[]==],"));
        for t in [RESOLVE_COMMON_LUA, RESOLVE_OPEN_PROJECT_LUA, RESOLVE_SAVE_VERSION_LUA] {
            assert!(!t.starts_with('\u{feff}'));
        }
    }

    #[test]
    fn project_names_keep_history_newest_first() {
        let dir = std::env::temp_dir().join(format!("rayhub_resolve_names_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();

        assert_eq!(resolve_project_names(&dir, Some("test")).unwrap(), vec!["test"]);
        // Renamed: the old name stays for lookup, the new one comes first
        assert_eq!(resolve_project_names(&dir, Some("promo")).unwrap(), vec!["promo", "test"]);
        // Back to an earlier name: no duplicates
        assert_eq!(resolve_project_names(&dir, Some(" test ")).unwrap(), vec!["test", "promo"]);
        for i in 0..20 {
            resolve_project_names(&dir, Some(&format!("name{}", i))).unwrap();
        }
        let names = resolve_project_names(&dir, Some("last")).unwrap();
        assert_eq!(names.len(), RESOLVE_NAMES_KEPT);
        assert_eq!(names[..2], ["last", "name19"]);

        let _ = fs::remove_dir_all(&dir);
    }
}

/// Clear error instead of "os error 2" when the configured executable is gone (app uninstalled or moved)
fn ensure_executable(executable_path: &str) -> Result<(), String> {
    if executable_path.trim().is_empty() {
        return Err("No executable path set. Set it in Settings → Software.".to_string());
    }
    if !Path::new(executable_path).exists() {
        return Err(format!(
            "Executable not found: {}\nThe app may have been uninstalled or moved. Set the path in Settings → Software, \
             or reset this project's own path in Project Settings → Software Tools.",
            executable_path
        ));
    }
    Ok(())
}

#[tauri::command]
async fn launch_software(input: LaunchSoftwareInput) -> Result<LaunchResult, String> {
    ensure_executable(&input.executable_path)?;
    let project_path = PathBuf::from(&input.project_path);

    // Determine file extension and software folder based on software
    let (file_extension, software_folder) = match input.software.to_lowercase().as_str() {
        "blender" => (".blend", "Blender"),
        "houdini" => (determine_houdini_extension(&input.executable_path), "Houdini"),
        "maya" => (".ma", "Maya"),
        "after effects" | "after-effects" => (".aep", "AfterEffects"),
        "photoshop" => (".psd", "Photoshop"),
        "cinema 4d" | "cinema4d" => (".c4d", "Cinema4D"),
        "substance" | "substance painter" => (".spp", "Substance"),
        "unreal" | "unreal engine" => (".uproject", "UnrealEngine"),
        "unity" => (".unity", "Unity"),
        "zbrush" => (".zpr", "ZBrush"),
        "marmoset" | "marmoset toolbag" => (".tbscene", "Marmoset"),
        _ => (".txt", "Unknown"), // fallback
    };

    // Unreal Engine has no file versioning: one UE project per RayHub project, scene/shot/context ignored
    if matches!(input.software.to_lowercase().as_str(), "unreal" | "unreal engine") {
        return launch_unreal(&project_path, &input);
    }

    // DaVinci Resolve is Compose-only: one Resolve project per nullSpace project, no software folder
    if matches!(input.software.to_lowercase().as_str(), "davinci" | "davinci resolve") {
        return launch_davinci(&project_path, &input).await;
    }

    // Determine target folder based on special context or scene
    let software_path = if let Some(ref context) = input.special_context {
        // Special contexts: Asset -> _GlobalAssets/, Compose -> _GlobalCompose/
        let context_folder = match context.to_lowercase().as_str() {
            "asset" => "_GlobalAssets",
            "comp" | "compose" => "_GlobalCompose",
            _ => software_folder,
        };
        project_path.join(context_folder)
    } else if let Some(ref scene_name) = input.scene_name {
        // Projects with scenes: Software/SCENE_CODE/
        let scene_folder = file_naming::sanitize_folder_name(scene_name);
        project_path.join(software_folder).join(scene_folder)
    } else {
        // Projects without scenes: Software/
        project_path.join(software_folder)
    };

    // Ensure target directory exists
    if !software_path.exists() {
        fs::create_dir_all(&software_path)
            .map_err(|e| format!("Failed to create target directory: {}", e))?;
    }

    // Build base name using file_naming module
    let base_name_with_scene_shot = if let (Some(scene_name), Some(shot_num)) = (&input.scene_name, input.shot_number) {
        // Use new naming format: PROJECT_SCENE_SHOT or PROJECT_SCENE_SHOT_CONTEXT
        let components = file_naming::FileNameComponents::new(
            input.project_name.clone(),
            scene_name.clone(),
            shot_num,
            input.special_context.clone(),
            0, // version doesn't matter for base name
            String::new(),
        );
        components.get_base_name()
    } else if let Some(ref context) = input.special_context {
        // Special context without scene/shot: PROJECT_CONTEXT or PROJECT_CONTEXT_ASSETNAME
        let project_base = file_naming::sanitize_folder_name(&input.project_name);
        let context_suffix = context.to_uppercase();
        if let Some(ref asset_name) = input.asset_name {
            // Sanitize: remove anything except alphanumeric
            let clean_name: String = asset_name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_uppercase();
            // PROJECT_CONTEXT_ASSETNAME (e.g., NEW20_ASSET_CAR)
            format!("{}_{}_{}", project_base, context_suffix, clean_name)
        } else {
            // Old format: PROJECT_CONTEXT (e.g., NEW20_ASSET)
            format!("{}_{}", project_base, context_suffix)
        }
    } else {
        // Fallback to simple project name if no scene/shot
        file_naming::sanitize_folder_name(&input.project_name)
    };

    let mut highest_version = 0;
    let mut latest_file: Option<PathBuf> = None;

    // Only this software's own files count as versions — exports (FBX/ABC) and backups (.blend1)
    // often share the document's name and version number.
    // Extensions match the version scanner in get_project_versions.
    let software_key = input.software.to_lowercase();
    let is_own_file = |file_name: &str| {
        let file_lower = file_name.to_lowercase();
        let own_extensions: &[&str] = match software_key.as_str() {
            "houdini" => &[".hip", ".hiplc", ".hipnc"],
            "photoshop" => &[".psd", ".psb"],
            "maya" => &[".ma", ".mb"],
            _ => &[],
        };
        if own_extensions.is_empty() {
            file_lower.ends_with(&file_extension.to_lowercase())
        } else {
            own_extensions.iter().any(|ext| file_lower.ends_with(ext))
        }
    };

    // Scan software directory for existing version files
    if let Ok(entries) = fs::read_dir(&software_path) {
        for entry in entries.flatten() {
            if let Ok(file_name) = entry.file_name().into_string() {
                // Base name followed by the version separator: asset CAR must not pick up CARBON's files
                if file_name.starts_with(&format!("{}_v", base_name_with_scene_shot))
                    && is_own_file(&file_name)
                    && file_naming::FileNameComponents::is_versioned(&file_name) {
                    // Extract version number using file_naming module
                    if let Some(version_num) = file_naming::FileNameComponents::extract_version(&file_name) {
                        if version_num > highest_version {
                            highest_version = version_num;
                            latest_file = Some(entry.path());
                        }
                    }
                }
            }
        }
    }

    // If file exists, open it. Otherwise create new v001
    let (file_path, file_name) = if let Some(existing_file) = latest_file {
        let file_name = existing_file.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        (existing_file, file_name)
    } else {
        // Create new file with v001 using file_naming module
        let file_name = if let (Some(scene_name), Some(shot_num)) = (&input.scene_name, input.shot_number) {
            let components = file_naming::FileNameComponents::new(
                input.project_name.clone(),
                scene_name.clone(),
                shot_num,
                input.special_context.clone(),
                1, // v001
                file_extension.to_string(),
            );
            components.build()
        } else {
            format!("{}_v001{}", base_name_with_scene_shot, file_extension)
        };
        let file_path = software_path.join(&file_name);
        (file_path, file_name)
    };

    // Launch software
    #[cfg(target_os = "windows")]
    {
        let software_lower = input.software.to_lowercase();
        println!("[LAUNCH] Software: '{}' -> '{}'", input.software, software_lower);

        // For After Effects, create project from template if it doesn't exist
        if (software_lower == "after effects" || software_lower == "after-effects") && !file_path.exists() {
            fs::write(&file_path, TEMPLATE_AEP)
                .map_err(|e| format!("Failed to create After Effects project from template: {}", e))?;
        }

        // For Blender, create project with path configuration if it doesn't exist
        if software_lower == "blender" && !file_path.exists() {
            println!("Creating new Blender file with path config: {:?}", file_path);

            // Create nullSpace folder in Documents for scripts
            let documents_dir = dirs::document_dir()
                .ok_or_else(|| "Could not determine Documents directory".to_string())?;

            let templates_dir = documents_dir.join("nullSpace").join("templates");

            // Create directories - return error if this fails
            std::fs::create_dir_all(&templates_dir)
                .map_err(|e| format!("Failed to create templates directory: {}", e))?;

            let script_path = templates_dir.join("blender_setup.py");

            // Write embedded script to temp file
            if let Err(e) = std::fs::write(&script_path, BLENDER_SETUP_PY) {
                println!("Warning: Failed to write temporary script: {}", e);
            } else {
                // Build scene and shot codes for render path
                let mut cmd = Command::new(&input.executable_path);
                cmd.arg("--background")
                    .arg("--python")
                    .arg(&script_path)
                    .arg("--")
                    .arg(file_path.to_str().unwrap())
                    .arg(&project_path);

                // Add scene and shot codes if available (new format: just scene name and shot number)
                if let (Some(scene_name), Some(shot_num)) = (&input.scene_name, input.shot_number) {
                    // Pass scene name directly (no SC_ prefix)
                    let scene_normalized = file_naming::sanitize_folder_name(scene_name);

                    // Pass shot number as 3-digit string (no SH prefix)
                    let shot_str = format!("{:03}", shot_num);

                    cmd.arg(&scene_normalized);
                    cmd.arg(&shot_str);

                    println!("Setting Blender render path with scene: {}, shot: {}", scene_normalized, shot_str);
                }

                // Spawn Blender process
                let child = cmd.spawn()
                    .map_err(|e| format!("Failed to run Blender setup: {}", e))?;

                let child_id = child.id();
                println!("Blender setup process started (PID: {})", child_id);

                // Wait for file to be created (max 30 seconds)
                let timeout = Duration::from_secs(30);
                let start = std::time::Instant::now();

                loop {
                    if file_path.exists() {
                        println!("✓ Blender file created successfully");
                        break;
                    }

                    if start.elapsed() > timeout {
                        println!("⚠ Timeout waiting for file creation");
                        break;
                    }

                    std::thread::sleep(Duration::from_millis(500));
                }

                // Force kill the background process using taskkill
                println!("Killing Blender background process {}", child_id);
                let kill_result = Command::new("taskkill")
                    .args(&["/F", "/PID", &child_id.to_string()])
                    .output();

                match kill_result {
                    Ok(output) => {
                        if output.status.success() {
                            println!("✓ Background process killed successfully");
                        } else {
                            println!("⚠ Failed to kill process: {:?}", String::from_utf8_lossy(&output.stderr));
                        }
                    }
                    Err(e) => {
                        println!("⚠ Error killing process: {}", e);
                    }
                }

                // Give it a moment to actually die
                std::thread::sleep(Duration::from_millis(500));
            }
        }

        // Log before launching
        println!("About to launch {} with file: {:?}", software_lower, file_path);
        println!("File exists before launch: {}", file_path.exists());

        // For Houdini, create project using hython if it doesn't exist.
        // Up to 120 s of waiting, so it runs off the async runtime
        if software_lower == "houdini" && !file_path.exists() {
            // hython of the Steam build is licensed through Steam — without it, it never finishes
            if is_steam_build(&input.executable_path) && !steam_running() {
                return Err("Houdini Indie from Steam needs Steam to create a new version: start Steam and try again".to_string());
            }
            let hython = find_hython_path(&input.executable_path)?;
            let exe = input.executable_path.clone();
            let target = file_path.clone();
            tauri::async_runtime::spawn_blocking(move || create_hip_file(&hython, &exe, &target))
                .await
                .map_err(|e| format!("Houdini file creation task failed: {}", e))??;
        }

        // Substance Painter can't open an empty .spp (a project needs a mesh): open Painter without a file —
        // the user creates the project via File > New and the RayHub startup script saves it under the version name
        if (software_lower == "substance" || software_lower == "substance painter") && !file_path.exists() {
            install_painter_autosave(&input.executable_path)?;

            let export_dir = software_path.join("Tex").join("Export");
            let _ = fs::create_dir_all(&export_dir);

            let launcher = SoftwareLaunchConfig::from_software_name(&input.software);
            let pid = launcher.launch_with(
                &input.executable_path,
                &["--export-path".to_string(), export_dir.to_string_lossy().to_string()],
                &[("RAYHUB_SPP_TARGET", file_path.to_string_lossy().to_string())],
            )?;
            let hint = format!("Create the project via File → New. nullSpace will save it as {}.", file_name);
            return Ok(LaunchResult { file_name, pid, hint: Some(hint) });
        }

        // For Cinema 4D, create the file via c4dpy — an empty .c4d can't be opened.
        // Up to 90 s of waiting, so it runs off the async runtime
        if (software_lower == "cinema4d" || software_lower == "cinema 4d") && !file_path.exists() {
            let exe = PathBuf::from(&input.executable_path);
            let target = file_path.clone();
            let shot = input.shot_number;
            tauri::async_runtime::spawn_blocking(move || create_c4d_file(&exe, &target, shot))
                .await
                .map_err(|e| format!("Cinema 4D file creation task failed: {}", e))??;
        }

        // If no software-specific creation ran, create an empty placeholder
        if !file_path.exists() {
            fs::write(&file_path, b"")
                .map_err(|e| format!("Failed to create file: {}", e))?;
        }

        // Use unified launcher for all software
        let launcher = SoftwareLaunchConfig::from_software_name(&input.software);
        let pid = launcher.launch(&input.executable_path, file_path.to_str().unwrap())?;

        return Ok(LaunchResult {
            file_name,
            pid,
            hint: None,
        });
    }

    #[cfg(target_os = "macos")]
    {
        let child = Command::new("open")
            .arg("-a")
            .arg(&input.executable_path)
            .arg(&file_path)
            .spawn()
            .map_err(|e| format!("Failed to launch software: {}", e))?;

        let pid = child.id();
        return Ok(LaunchResult {
            file_name,
            pid,
            hint: None,
        });
    }

    #[cfg(target_os = "linux")]
    {
        let child = Command::new(&input.executable_path)
            .arg(&file_path)
            .current_dir(&project_path)
            .spawn()
            .map_err(|e| format!("Failed to launch software: {}", e))?;

        let pid = child.id();
        return Ok(LaunchResult {
            file_name,
            pid,
            hint: None,
        });
    }
}

#[tauri::command]
async fn launch_software_without_project(executable_path: String, software: String) -> Result<(), String> {
    ensure_executable(&executable_path)?;
    println!("[LAUNCH_NO_PROJECT] Launching {} without project context", software);

    #[cfg(target_os = "windows")]
    {
        let software_lower = software.to_lowercase();

        // Houdini from Steam: start the exe the way a double click in its folder does (bin as the working
        // folder, no extra env, no hidden window) — that is what brings Steam up when it's closed
        if software_lower == "houdini" && is_steam_build(&executable_path) {
            let bin = Path::new(&executable_path).parent().ok_or("Invalid Houdini path")?;
            Command::new(&executable_path)
                .current_dir(bin)
                .spawn()
                .map_err(|e| format!("Failed to launch Houdini: {}", e))?;

            println!("[LAUNCH_NO_PROJECT] Launched Houdini (Steam) from {}", bin.display());
            Ok(())
        } else if software_lower == "houdini" {
            // Special handling for Houdini - launch directly with configured executable and env vars (same as project launch)
            houdini_command(Path::new(&executable_path), &executable_path)
                .spawn()
                .map_err(|e| format!("Failed to launch Houdini: {}", e))?;

            println!("[LAUNCH_NO_PROJECT] Successfully launched Houdini: {}", executable_path);
            Ok(())
        } else {
            // Default behavior for other software
            Command::new(&executable_path)
                .spawn()
                .map_err(|e| format!("Failed to launch software: {}", e))?;

            println!("[LAUNCH_NO_PROJECT] Successfully launched {}", software);
            Ok(())
        }
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-a")
            .arg(&executable_path)
            .spawn()
            .map_err(|e| format!("Failed to launch software: {}", e))?;

        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        Command::new(&executable_path)
            .spawn()
            .map_err(|e| format!("Failed to launch software: {}", e))?;

        Ok(())
    }
}

#[tauri::command]
async fn open_in_explorer(path: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open explorer: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open finder: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to open file manager: {}", e))?;
    }

    Ok(())
}

#[tauri::command]
async fn reveal_in_explorer(path: String) -> Result<(), String> {
    use std::path::Path;
    let path_obj = Path::new(&path);

    #[cfg(target_os = "windows")]
    {
        // Check if path is a directory or file
        let win_path = path.replace('/', "\\");
        if path_obj.is_dir() {
            Command::new("explorer")
                .arg(&win_path)
                .spawn()
                .map_err(|e| format!("Failed to open folder in explorer: {}", e))?;
        } else {
            Command::new("explorer")
                .arg("/select,")
                .arg(&win_path)
                .spawn()
                .map_err(|e| format!("Failed to reveal in explorer: {}", e))?;
        }
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Failed to reveal in finder: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        // For Linux, try to use the file manager's reveal functionality
        // Different DEs have different commands, so we try common ones
        let result = Command::new("dbus-send")
            .arg("--session")
            .arg("--dest=org.freedesktop.FileManager1")
            .arg("--type=method_call")
            .arg("/org/freedesktop/FileManager1")
            .arg("org.freedesktop.FileManager1.ShowItems")
            .arg(format!("array:string:file://{}", path))
            .arg("string:")
            .spawn();

        if result.is_err() {
            // Fallback to opening parent directory
            let parent = path_obj.parent()
                .ok_or_else(|| "Failed to get parent directory".to_string())?;
            Command::new("xdg-open")
                .arg(parent)
                .spawn()
                .map_err(|e| format!("Failed to open file manager: {}", e))?;
        }
    }

    Ok(())
}

#[tauri::command]
async fn open_file(file_path: String) -> Result<(), String> {
    let p = std::path::Path::new(&file_path);
    if !p.exists() {
        return Err(format!("File does not exist: {}", file_path));
    }

    #[cfg(target_os = "windows")]
    {
        // Through Explorer, as a double-click there: apps like Photos ask "Is this file from a trusted source?"
        // about a downloaded file when another program hands it over, not when Explorer does.
        // Explorer also takes the path as one argument, so & ^ % in it are safe (cmd /c start broke on them)
        Command::new("explorer")
            .arg(file_path.replace('/', "\\"))
            .spawn()
            .map_err(|e| format!("Failed to open file: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&file_path)
            .spawn()
            .map_err(|e| format!("Failed to open file: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(&file_path)
            .spawn()
            .map_err(|e| format!("Failed to open file: {}", e))?;
    }

    Ok(())
}

#[derive(Serialize)]
struct OpenFileResult {
    file_name: String,
    pid: u32,
}

#[tauri::command]
async fn copy_file_to_clipboard(path: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let escaped = path.replace('\'', "''");
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $fc = [System.Collections.Specialized.StringCollection]::new(); \
             $fc.Add('{}'); \
             [System.Windows.Forms.Clipboard]::SetFileDropList($fc)",
            escaped
        );
        Command::new("powershell")
            .creation_flags(CREATE_NO_WINDOW)
            .args(&["-NonInteractive", "-Command", &script])
            .spawn()
            .map_err(|e| format!("Failed to copy file to clipboard: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
fn rename_attachment_folder(project_path: String, old_subdir: String, new_subdir: String) -> Result<(), String> {
    let base = std::path::PathBuf::from(&project_path).join("_attachments");
    let old_path = old_subdir.split('/').filter(|s| !s.is_empty()).fold(base.clone(), |p, s| p.join(s));
    let new_path = new_subdir.split('/').filter(|s| !s.is_empty()).fold(base, |p, s| p.join(s));
    if !old_path.exists() {
        return Ok(());
    }
    if let Some(parent) = new_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create parent dir: {}", e))?;
    }
    fs::rename(&old_path, &new_path).map_err(|e| format!("Failed to rename attachment folder: {}", e))?;
    Ok(())
}

#[tauri::command]
async fn open_file_with_tracking(file_path: String, executable_path: String) -> Result<OpenFileResult, String> {
    ensure_executable(&executable_path)?;
    use std::path::Path;

    let path = Path::new(&file_path);
    let file_name = path.file_name()
        .and_then(|n| n.to_str())
        .ok_or("Invalid file name")?
        .to_string();

    #[cfg(target_os = "windows")]
    {
        // Detect software type from file extension
        // Use unified launcher based on file extension
        let file_extension = path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("");

        let launcher = SoftwareLaunchConfig::from_extension(file_extension);
        let pid = launcher.launch(&executable_path, &file_path)?;

        Ok(OpenFileResult { file_name, pid })
    }

    #[cfg(not(target_os = "windows"))]
    {
        // For macOS and Linux, use open/xdg-open (no PID tracking for now)
        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg("-a")
                .arg(&executable_path)
                .arg(&file_path)
                .spawn()
                .map_err(|e| format!("Failed to open file: {}", e))?;
        }

        #[cfg(target_os = "linux")]
        {
            Command::new(&executable_path)
                .arg(&file_path)
                .spawn()
                .map_err(|e| format!("Failed to open file: {}", e))?;
        }

        // Return dummy PID (0) for non-Windows platforms
        Ok(OpenFileResult { file_name, pid: 0 })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct FileNode {
    name: String,
    path: String,
    is_dir: bool,
    children: Option<Vec<FileNode>>,
    /// Files: last modified, ms since the epoch (Project Structure thumbnails check their cache against it)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified: Option<u64>,
}

#[tauri::command]
fn get_folder_structure(path: String) -> Result<Vec<FileNode>, String> {
    let p = std::path::Path::new(&path);
    if !p.exists() {
        return Err("Path does not exist".to_string());
    }
    if !p.is_dir() {
        return Err("Path is not a directory".to_string());
    }
    read_dir_recursive(&path, 3) // Display up to 3 levels of folder depth
}

fn read_dir_recursive(path: &str, max_depth: usize) -> Result<Vec<FileNode>, String> {
    if max_depth == 0 {
        return Ok(vec![]);
    }

    let path_obj = std::path::Path::new(path);
    if !path_obj.exists() {
        return Err(format!("Path does not exist: {}", path));
    }

    let entries = fs::read_dir(path_obj)
        .map_err(|e| format!("Failed to read directory: {}", e))?;

    let mut nodes = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read entry: {}", e))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let is_dir = path.is_dir();

        let children = if is_dir {
            Some(read_dir_recursive(&path.to_string_lossy(), max_depth - 1).unwrap_or_default())
        } else {
            None
        };

        // On Windows the directory listing already carries this: no extra disk access
        let modified = if is_dir {
            None
        } else {
            entry.metadata().ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
        };

        nodes.push(FileNode {
            name,
            path: path.to_string_lossy().to_string(),
            is_dir,
            children,
            modified,
        });
    }

    // Sort: items without underscore first, then items with underscore
    // Within each group: directories first, then files (alphabetically)
    nodes.sort_by(|a, b| {
        let a_starts_underscore = a.name.starts_with('_');
        let b_starts_underscore = b.name.starts_with('_');

        match (a_starts_underscore, b_starts_underscore) {
            (false, true) => std::cmp::Ordering::Less,  // a without _ comes before b with _
            (true, false) => std::cmp::Ordering::Greater, // a with _ comes after b without _
            _ => {
                // Both have same underscore status, sort by dir/file, then alphabetically
                match (a.is_dir, b.is_dir) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                }
            }
        }
    });

    Ok(nodes)
}

#[tauri::command]
async fn set_project_thumbnail(project_path: String, image_path: String) -> Result<String, String> {
    let project_dir = PathBuf::from(&project_path);
    let source_path = PathBuf::from(&image_path);

    if !source_path.exists() {
        return Err("Source image does not exist".to_string());
    }

    // Create .thumbnails directory if it doesn't exist
    let thumbnails_dir = project_dir.join(".thumbnails");
    fs::create_dir_all(&thumbnails_dir)
        .map_err(|e| format!("Failed to create .thumbnails directory: {}", e))?;

    // Delete old project thumbnails (with any extension and timestamp)
    if let Ok(entries) = fs::read_dir(&thumbnails_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str.starts_with("project_thumbnail") {
                let _ = fs::remove_file(entry.path()); // Ignore errors
            }
        }
    }

    // Also clean up old thumbnails from project root (migration)
    if let Ok(entries) = fs::read_dir(&project_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str.starts_with(".thumbnail") {
                let _ = fs::remove_file(entry.path()); // Ignore errors
            }
        }
    }

    // Get file extension
    let extension = source_path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg");

    // Add timestamp to force cache refresh
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();

    let thumbnail_name = format!("project_thumbnail_{}.{}", timestamp, extension);
    let dest_path = thumbnails_dir.join(&thumbnail_name);

    // Copy the file
    fs::copy(&source_path, &dest_path)
        .map_err(|e| format!("Failed to copy thumbnail: {}", e))?;

    // Return relative path from project root
    Ok(format!(".thumbnails/{}", thumbnail_name))
}

#[tauri::command]
async fn set_scene_preview(project_path: String, scene_number: u32, image_path: String) -> Result<String, String> {
    let project_dir = PathBuf::from(&project_path);
    let source_path = PathBuf::from(&image_path);

    if !source_path.exists() {
        return Err("Source image does not exist".to_string());
    }

    // Create .thumbnails directory if it doesn't exist
    let thumbnails_dir = project_dir.join(".thumbnails");
    fs::create_dir_all(&thumbnails_dir)
        .map_err(|e| format!("Failed to create .thumbnails directory: {}", e))?;

    // Create scene directory
    let scene_dir = thumbnails_dir.join(format!("scene{:03}", scene_number));
    fs::create_dir_all(&scene_dir)
        .map_err(|e| format!("Failed to create scene directory: {}", e))?;

    // Delete old scene preview
    if let Ok(entries) = fs::read_dir(&scene_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str.starts_with("scene") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    // Get file extension
    let extension = source_path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg");

    // Add timestamp to force cache refresh
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();

    let preview_name = format!("scene{:03}_{}.{}", scene_number, timestamp, extension);
    let dest_path = scene_dir.join(&preview_name);

    // Copy the file
    fs::copy(&source_path, &dest_path)
        .map_err(|e| format!("Failed to copy preview: {}", e))?;

    // Return relative path from project root
    Ok(format!(".thumbnails/scene{:03}/{}", scene_number, preview_name))
}

#[tauri::command]
async fn set_shot_preview(project_path: String, scene_number: u32, shot_number: u32, image_path: String) -> Result<String, String> {
    let project_dir = PathBuf::from(&project_path);
    let source_path = PathBuf::from(&image_path);

    if !source_path.exists() {
        return Err("Source image does not exist".to_string());
    }

    // Create .thumbnails directory if it doesn't exist
    let thumbnails_dir = project_dir.join(".thumbnails");
    fs::create_dir_all(&thumbnails_dir)
        .map_err(|e| format!("Failed to create .thumbnails directory: {}", e))?;

    // Create scene directory
    let scene_dir = thumbnails_dir.join(format!("scene{:03}", scene_number));
    fs::create_dir_all(&scene_dir)
        .map_err(|e| format!("Failed to create scene directory: {}", e))?;

    // Delete old shot preview
    let shot_pattern = format!("shot{:03}", shot_number);
    if let Ok(entries) = fs::read_dir(&scene_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name_str = file_name.to_string_lossy();
            if name_str.starts_with(&shot_pattern) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    // Get file extension
    let extension = source_path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg");

    // Add timestamp to force cache refresh
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis();

    let preview_name = format!("shot{:03}_{}.{}", shot_number, timestamp, extension);
    let dest_path = scene_dir.join(&preview_name);

    // Copy the file
    fs::copy(&source_path, &dest_path)
        .map_err(|e| format!("Failed to copy preview: {}", e))?;

    // Return relative path from project root
    Ok(format!(".thumbnails/scene{:03}/{}", scene_number, preview_name))
}

#[derive(Debug, Serialize)]
struct ProjectVersion {
    name: String,
    path: String,
    software: Vec<String>,
    created_at: u64,  // Unix timestamp in seconds
    modified_at: u64, // Unix timestamp in seconds
    is_versioned: bool, // true if file has _v### pattern, false otherwise
}

#[tauri::command]
async fn get_project_versions(project_path: String) -> Result<Vec<ProjectVersion>, String> {
    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<ProjectVersion>, String> {
    let project_dir = PathBuf::from(&project_path);

    // Get project metadata
    let project = read_project_metadata(&project_dir)?;
    let base_name = file_naming::sanitize_folder_name(&project.name);
    let has_scenes = project.has_scenes.unwrap_or(false);

    let mut versions = Vec::new();

    // List of software folders to search
    let software_folders = SOFTWARE_FOLDERS;

    // Helper function to scan a directory for version files
    fn scan_directory_for_versions(
        dir: &PathBuf,
        base_name: &str,
        versions: &mut Vec<ProjectVersion>,
        expected_software_folder: Option<&str>,
    ) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Ok(file_type) = entry.file_type() {
                    if file_type.is_file() {
                        let file_name = entry.file_name();
                        let file_name_str = file_name.to_string_lossy();
                        let file_path = entry.path();

                        // Determine software by extension
                        let extension = file_path.extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("")
                            .to_lowercase();

                        // Skip .blend1 backup files
                        if extension == "blend1" {
                            continue;
                        }

                        // Check if file matches known software extensions
                        let software_name = match extension.as_str() {
                            "blend" => Some("Blender"),
                            "hip" | "hiplc" | "hipnc" => Some("Houdini"),
                            "ma" | "mb" => Some("Maya"),
                            "aep" => Some("After Effects"),
                            "psd" | "psb" => Some("Photoshop"),
                            "c4d" => Some("Cinema 4D"),
                            "spp" => Some("Substance Painter"),
                            "uproject" => Some("Unreal Engine"),
                            "unity" => Some("Unity"),
                            "zpr" => Some("ZBrush"),
                            "tbscene" => Some("Marmoset"),
                            "drp" => Some("DaVinci Resolve"),
                            _ => None,
                        };

                        // Skip files with unknown extensions
                        if software_name.is_none() {
                            continue;
                        }

                        // Filter by expected software folder if specified
                        if let Some(expected) = expected_software_folder {
                            if software_name.unwrap() != expected {
                                continue;
                            }
                        }

                        // Check if file is versioned using file_naming module
                        let is_versioned = file_naming::FileNameComponents::is_versioned(&file_name_str);
                        let starts_with_base = file_name_str.starts_with(base_name);

                        // Only include versioned files that start with project name
                        if is_versioned && starts_with_base {
                            // Get file creation and modification time
                            let (created_at, modified_at) = if let Ok(metadata) = entry.metadata() {
                                let created = if let Ok(created) = metadata.created() {
                                    created.duration_since(std::time::UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs()
                                } else {
                                    0
                                };
                                let modified = if let Ok(modified) = metadata.modified() {
                                    modified.duration_since(std::time::UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs()
                                } else {
                                    0
                                };
                                (created, modified)
                            } else {
                                (0, 0)
                            };

                            versions.push(ProjectVersion {
                                name: file_name_str.to_string(),
                                path: file_path.to_string_lossy().to_string(),
                                software: vec![software_name.unwrap().to_string()],
                                created_at,
                                modified_at,
                                is_versioned: true,
                            });
                        }
                    }
                }
            }
        }
    }

    // Map folder names to expected software names for filtering
    fn get_expected_software_name(folder: &str) -> Option<&'static str> {
        match folder {
            "Blender" => Some("Blender"),
            "Houdini" => Some("Houdini"),
            "Maya" => Some("Maya"),
            "AfterEffects" => Some("After Effects"),
            "Photoshop" => Some("Photoshop"),
            "Cinema4D" => Some("Cinema 4D"),
            "Substance" => Some("Substance Painter"),
            "UnrealEngine" => Some("Unreal Engine"),
            "Unity" => Some("Unity"),
            "ZBrush" => Some("ZBrush"),
            "Marmoset" => Some("Marmoset"),
            "DaVinci" => Some("DaVinci Resolve"),
            _ => None,
        }
    }

    // Search in each software folder
    for software_folder in software_folders {
        let software_dir = project_dir.join(software_folder);
        if !software_dir.exists() {
            continue;
        }

        let expected_software = get_expected_software_name(software_folder);

        if has_scenes {
            // For projects with scenes: scan Software/SCENE_CODE/ directories
            if let Ok(entries) = fs::read_dir(&software_dir) {
                for entry in entries.flatten() {
                    if let Ok(file_type) = entry.file_type() {
                        if file_type.is_dir() {
                            let scene_dir = entry.path();
                            let dir_name = entry.file_name().to_string_lossy().to_string();
                            // Skip hidden and special folders
                            if !dir_name.starts_with('.') && !dir_name.starts_with('_') {
                                scan_directory_for_versions(&scene_dir, &base_name, &mut versions, expected_software);
                            }
                        }
                    }
                }
            }
        } else {
            // For projects without scenes: scan Software/ directly
            scan_directory_for_versions(&software_dir, &base_name, &mut versions, expected_software);
        }
    }

    // Also scan special context folders: _GlobalAssets and _GlobalCompose (no filtering)
    let special_folders = vec!["_GlobalAssets", "_GlobalCompose"];
    for special_folder in special_folders {
        let special_dir = project_dir.join(special_folder);
        if special_dir.exists() {
            scan_directory_for_versions(&special_dir, &base_name, &mut versions, None);
        }
    }

    // Sort versions by name
    versions.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(versions)
    })
    .await
    .map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    println!("[PERF] get_project_versions: {}ms", t.elapsed().as_millis());
    result
}

#[tauri::command]
async fn extract_blend_thumbnail(path: String) -> Result<Option<String>, String> {
    if std::path::Path::new(&path).extension().and_then(|e| e.to_str()) != Some("blend") {
        return Err("File must be a .blend file".to_string());
    }
    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, String> {
        blend_thumbnail::extract_blend_thumbnail(&path)
    })
    .await
    .map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    println!("[PERF] extract_blend_thumbnail: {}ms", t.elapsed().as_millis());
    result
}

#[tauri::command]
async fn extract_psd_thumbnail(path: String) -> Result<Option<String>, String> {
    let ext = std::path::Path::new(&path)
        .extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext != "psd" && ext != "psb" {
        return Err("File must be a .psd or .psb file".to_string());
    }
    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, String> {
        psd_thumbnail::extract_psd_thumbnail(&path)
    })
    .await
    .map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    println!("[PERF] extract_psd_thumbnail: {}ms", t.elapsed().as_millis());
    result
}

#[tauri::command]
async fn extract_c4d_thumbnail(path: String) -> Result<Option<String>, String> {
    let ext = std::path::Path::new(&path)
        .extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    if ext != "c4d" {
        return Err("File must be a .c4d file".to_string());
    }
    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Option<String>, String> {
        c4d_thumbnail::extract_c4d_thumbnail(&path)
    })
    .await
    .map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    println!("[PERF] extract_c4d_thumbnail: {}ms", t.elapsed().as_millis());
    result
}

#[tauri::command]
async fn get_file_mtime(path: String) -> Result<u64, String> {
    tauri::async_runtime::spawn_blocking(move || -> Result<u64, String> {
        let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
        let mtime = meta.modified().map_err(|e| e.to_string())?;
        mtime
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn cleanup_backup_files(project_path: String) -> Result<u32, String> {
    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<u32, String> {
        let project_dir = PathBuf::from(&project_path);
        let mut deleted_count = 0u32;

        let software_folders = SOFTWARE_FOLDERS;

        for software_folder in software_folders {
            let software_dir = project_dir.join(software_folder);
            if software_dir.exists() {
                for entry in WalkDir::new(&software_dir).max_depth(2).into_iter().flatten() {
                    if entry.file_type().is_file() {
                        let file_path = entry.path();
                        let is_blend1 = file_path.extension()
                            .and_then(|e| e.to_str())
                            .map_or(false, |e| e.eq_ignore_ascii_case("blend1"));
                        if is_blend1 {
                            if fs::remove_file(file_path).is_ok() {
                                deleted_count += 1;
                                println!("Deleted backup file: {:?}", file_path);
                            }
                        }
                    }
                }
            }
        }

        Ok(deleted_count)
    })
    .await
    .map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    println!("[PERF] cleanup_backup_files: {}ms", t.elapsed().as_millis());
    result
}

#[tauri::command]
async fn delete_shot_files(
    window: tauri::Window,
    project_path: String,
    shot_number: u32,
    scene_number: u32,
) -> Result<u32, String> {
    trash_shot_files(project_path, shot_number, scene_number, owner_hwnd(&window)).await
}

async fn trash_shot_files(project_path: String, shot_number: u32, scene_number: u32, owner: isize) -> Result<u32, String> {
    let project_dir = PathBuf::from(&project_path);
    // User files (versions, render folders) go to the Recycle Bin in one operation at the end
    let mut to_trash: Vec<PathBuf> = Vec::new();

    // Get project name and scene name from metadata
    let metadata_path = project_dir.join(".project-metadata.json");
    let (project_name, scene_name) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find scene by number
            let scene = project.scenes
                .and_then(|scenes| scenes.into_iter().find(|s| s.number == scene_number));

            if let Some(scene) = scene {
                (project.name, scene.name)
            } else {
                return Err("Scene not found".to_string());
            }
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Version files of the shot: same search as shot renumbering — versions live in Software/SCENE/,
    // so a scan of the software folder root alone found nothing
    let version_files = find_shot_files(&project_dir, &project_name, &scene_name, shot_number)?;
    let deleted_count = version_files.len() as u32;
    to_trash.extend(version_files);

    // Shot folders: name is just the number, e.g. "001", not "SH001"; scene folders use the sanitized
    // scene name. An empty sanitized name would point at the software folder itself — skip folders then
    let shot_folder_name = format!("{:03}", shot_number);
    let scene_code = if scene_number > 0 {
        Some(file_naming::sanitize_folder_name(&scene_name))
    } else {
        None // shots-only mode
    };
    let folders_allowed = scene_code.as_deref() != Some("");

    if folders_allowed {
        for (software, folders) in SOFTWARE_RENDER_FOLDERS {
            let software_path = project_dir.join(software);
            if !software_path.exists() {
                continue;
            }
            for folder in folders {
                let shot_folder = if let Some(ref sc) = scene_code {
                    // Scene mode: {Software}/{scene}/{Render|Output}/{Preview|Final}/{shot}
                    // e.g. Blender/HUSKY/Render/Preview/001
                    software_path.join(sc).join(folder).join(&shot_folder_name)
                } else {
                    // Shots-only mode: {Software}/{Render|Output}/{Preview|Final}/{shot}
                    software_path.join(folder).join(&shot_folder_name)
                };
                to_trash.push(shot_folder);
            }
        }

        // Compose render folders of the shot: _GlobalCompose/{scene}/Output/{Preview|Final}/{shot}
        if let Some(ref sc) = scene_code {
            let compose_output = project_dir.join("_GlobalCompose").join(sc).join("Output");
            to_trash.push(compose_output.join("Preview").join(&shot_folder_name));
            to_trash.push(compose_output.join("Final").join(&shot_folder_name));
        }
    }

    // One Recycle Bin operation; on "cancelled" nothing below runs and the frontend keeps the shot
    let to_trash = trash::paths_inside(&project_dir, &to_trash)?;
    trash_paths(to_trash, owner).await?;

    // Thumbnails are a cache: deleted for good (files matching shot{:03}_*.*)
    let scene_thumbnails_dir = project_dir
        .join(".thumbnails")
        .join(format!("scene{:03}", scene_number));

    if scene_thumbnails_dir.exists() {
        let shot_pattern = format!("shot{:03}_", shot_number);

        if let Ok(entries) = fs::read_dir(&scene_thumbnails_dir) {
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                let name_str = file_name.to_string_lossy();
                if name_str.starts_with(&shot_pattern) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    Ok(deleted_count)
}

#[tauri::command]
async fn delete_scene_files(window: tauri::Window, project_path: String, scene_number: u32) -> Result<u32, String> {
    trash_scene_files(project_path, scene_number, owner_hwnd(&window)).await
}

async fn trash_scene_files(project_path: String, scene_number: u32, owner: isize) -> Result<u32, String> {
    let project_dir = PathBuf::from(&project_path);
    let mut deleted_count = 0u32;
    // User files go to the Recycle Bin in one operation at the end
    let mut to_trash: Vec<PathBuf> = Vec::new();

    // Get project name and scene name from metadata
    let metadata_path = project_dir.join(".project-metadata.json");
    let (project_name, scene_name) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find scene by number
            let scene = project.scenes
                .and_then(|scenes| scenes.into_iter().find(|s| s.number == scene_number));

            if let Some(scene) = scene {
                (project.name, scene.name)
            } else {
                return Err("Scene not found".to_string());
            }
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Build scene pattern using file_naming module: PROJECT_SCENE_
    let scene_pattern = file_naming::FileNameComponents::scene_pattern(&project_name, &scene_name);

    // List of software folders to search
    let software_folders = SCENE_SOFTWARE_FOLDERS;

    // Search in each software folder
    for software_folder in software_folders {
        let software_dir = project_dir.join(software_folder);
        if !software_dir.exists() {
            continue;
        }

        if let Ok(entries) = fs::read_dir(&software_dir) {
            for entry in entries.flatten() {
                if let Ok(file_type) = entry.file_type() {
                    if file_type.is_file() {
                        let file_name = entry.file_name();
                        let file_name_str = file_name.to_string_lossy();
                        let file_path = entry.path();

                        // Check if file matches scene pattern (PROJECT_SCENE_)
                        if file_name_str.contains(&scene_pattern) {
                            to_trash.push(file_path);
                            deleted_count += 1;
                        }
                    }
                }
            }
        }
    }

    // Scene folders use the sanitized scene name, as on creation. An empty name would point at
    // the whole software folder (and the whole _GlobalCompose) — never delete folders then
    let scene_code = file_naming::sanitize_folder_name(&scene_name);
    if !scene_code.is_empty() {
        for software in SCENE_SOFTWARE_FOLDERS {
            let scene_folder = project_dir.join(software).join(&scene_code);
            if scene_folder.exists() {
                to_trash.push(scene_folder);
                deleted_count += 1;
            }
        }

        let global_compose_scene = project_dir.join("_GlobalCompose").join(&scene_code);
        if global_compose_scene.exists() {
            to_trash.push(global_compose_scene);
            deleted_count += 1;
        }
    }

    // One Recycle Bin operation; on "cancelled" nothing below runs and the frontend keeps the scene
    let to_trash = trash::paths_inside(&project_dir, &to_trash)?;
    trash_paths(to_trash, owner).await?;

    // Thumbnails are a cache: deleted for good (all shot thumbnails of this scene)
    let scene_thumbnail_dir = project_dir
        .join(".thumbnails")
        .join(format!("scene{:03}", scene_number));

    if scene_thumbnail_dir.exists() {
        let _ = fs::remove_dir_all(&scene_thumbnail_dir);
    }

    Ok(deleted_count)
}

#[tauri::command]
async fn move_version_to_shot(
    version_path: String,
    project_path: String,
    target_shot_id: String,
) -> Result<String, String> {
    let version_file = PathBuf::from(&version_path);

    if !version_file.exists() {
        return Err("Version file not found".to_string());
    }

    let file_name = version_file.file_name()
        .ok_or("Invalid file name")?
        .to_str()
        .ok_or("Invalid file name encoding")?;

    // Parse current file using file_naming module
    let mut components = file_naming::FileNameComponents::parse(file_name)
        .ok_or("Failed to parse file name")?;

    // Get target shot's scene from project metadata
    let project_dir = PathBuf::from(&project_path);
    let metadata_path = project_dir.join(".project-metadata.json");
    let (target_shot_number, target_scene_name) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find the target shot by ID
            let shot = project.shots
                .and_then(|shots| shots.into_iter().find(|s| s.id == target_shot_id))
                .ok_or("Target shot not found")?;

            let shot_number = shot.number;

            // Find the scene by ID (if shot has a scene)
            let scene_name = if let Some(scene_id) = &shot.scene_id {
                project.scenes
                    .and_then(|scenes| scenes.into_iter().find(|s| s.id == *scene_id))
                    .map(|scene| scene.name)
                    .ok_or("Scene not found for target shot")?
            } else {
                // Shots-only mode: no scene
                String::new()
            };

            (shot_number, scene_name)
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Update components with new shot and scene (sanitize scene name from metadata)
    components.shot_number = target_shot_number;
    let sanitized_scene = file_naming::sanitize_folder_name(&target_scene_name);
    components.scene_name = sanitized_scene.clone();

    // Build new file name
    let new_file_name = components.build();

    // Determine target directory: for projects with scenes, move to target scene folder
    let target_dir = if !target_scene_name.is_empty() {
        // Go up from scene folder to software folder, then into target scene folder
        let software_dir = version_file.parent()
            .and_then(|p| p.parent())
            .ok_or("Cannot determine software directory")?;
        let target = software_dir.join(&sanitized_scene);
        if !target.exists() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("Failed to create target directory: {}", e))?;
        }
        target
    } else {
        // Shots-only mode: same directory
        version_file.parent().ok_or("No parent directory")?.to_path_buf()
    };

    let new_path = target_dir.join(&new_file_name);

    // Move the file
    fs::rename(&version_file, &new_path)
        .map_err(|e| format!("Failed to move file: {}", e))?;

    Ok(new_path.to_string_lossy().to_string())
}

#[tauri::command]
async fn copy_version_to_shot(
    version_path: String,
    project_path: String,
    target_shot_id: String,
) -> Result<String, String> {
    let version_file = PathBuf::from(&version_path);

    if !version_file.exists() {
        return Err("Version file not found".to_string());
    }

    let file_name = version_file.file_name()
        .ok_or("Invalid file name")?
        .to_str()
        .ok_or("Invalid file name encoding")?;

    // Parse current file using file_naming module
    let mut components = file_naming::FileNameComponents::parse(file_name)
        .ok_or("Failed to parse file name")?;

    // Get target shot's scene from project metadata
    let project_dir = PathBuf::from(&project_path);
    let metadata_path = project_dir.join(".project-metadata.json");
    let (target_shot_number, target_scene_name) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find the target shot by ID
            let shot = project.shots
                .and_then(|shots| shots.into_iter().find(|s| s.id == target_shot_id))
                .ok_or("Target shot not found")?;

            let shot_number = shot.number;

            // Find the scene by ID (if shot has a scene)
            let scene_name = if let Some(scene_id) = &shot.scene_id {
                project.scenes
                    .and_then(|scenes| scenes.into_iter().find(|s| s.id == *scene_id))
                    .map(|scene| scene.name)
                    .ok_or("Scene not found for target shot")?
            } else {
                // Shots-only mode: no scene
                String::new()
            };

            (shot_number, scene_name)
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Update components with new shot and scene (sanitize scene name from metadata)
    components.shot_number = target_shot_number;
    let sanitized_scene = file_naming::sanitize_folder_name(&target_scene_name);
    components.scene_name = sanitized_scene.clone();

    // Build new file name
    let new_file_name = components.build();

    // Determine target directory: for projects with scenes, copy to target scene folder
    let target_dir = if !target_scene_name.is_empty() {
        // Go up from scene folder to software folder, then into target scene folder
        let software_dir = version_file.parent()
            .and_then(|p| p.parent())
            .ok_or("Cannot determine software directory")?;
        let target = software_dir.join(&sanitized_scene);
        if !target.exists() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("Failed to create target directory: {}", e))?;
        }
        target
    } else {
        // Shots-only mode: same directory
        version_file.parent().ok_or("No parent directory")?.to_path_buf()
    };

    let new_path = target_dir.join(&new_file_name);

    // Copy the file
    fs::copy(&version_file, &new_path)
        .map_err(|e| format!("Failed to copy file: {}", e))?;

    Ok(new_path.to_string_lossy().to_string())
}

#[tauri::command]
async fn get_directory_size(path: String) -> Result<u64, String> {
    fn calculate_size(dir: &PathBuf) -> Result<u64, std::io::Error> {
        let mut total_size = 0u64;

        if dir.is_dir() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();

                if path.is_dir() {
                    total_size += calculate_size(&path)?;
                } else {
                    total_size += entry.metadata()?.len();
                }
            }
        }

        Ok(total_size)
    }

    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || calculate_size(&PathBuf::from(&path)))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Failed to calculate directory size: {}", e));
    #[cfg(debug_assertions)]
    println!("[PERF] get_directory_size: {}ms", t.elapsed().as_millis());
    result
}

#[tauri::command]
fn get_file_size(path: String) -> Result<u64, String> {
    std::fs::metadata(&path)
        .map(|m| m.len())
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_url(url: String) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;

        Command::new("cmd")
            .args(&["/c", "start", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {}", e))?;
    }

    Ok(())
}

#[tauri::command]
async fn open_links_in_browser(links: Vec<Link>) -> Result<(), String> {
    if links.is_empty() {
        // If no links provided, open default browser with empty page
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;

            Command::new("cmd")
                .args(&["/c", "start", "http://"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Failed to open browser: {}", e))?;
        }

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg("-a")
                .arg("Safari")
                .spawn()
                .map_err(|e| format!("Failed to open browser: {}", e))?;
        }

        #[cfg(target_os = "linux")]
        {
            Command::new("xdg-open")
                .arg("about:blank")
                .spawn()
                .map_err(|e| format!("Failed to open browser: {}", e))?;
        }
    } else {
        // Open each link in a new tab
        for link in links {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;

                Command::new("cmd")
                    .args(&["/c", "start", &link.url])
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn()
                    .map_err(|e| format!("Failed to open URL {}: {}", link.url, e))?;
            }

            #[cfg(target_os = "macos")]
            {
                Command::new("open")
                    .arg(&link.url)
                    .spawn()
                    .map_err(|e| format!("Failed to open URL {}: {}", link.url, e))?;
            }

            #[cfg(target_os = "linux")]
            {
                Command::new("xdg-open")
                    .arg(&link.url)
                    .spawn()
                    .map_err(|e| format!("Failed to open URL {}: {}", link.url, e))?;
            }

            // Small delay to avoid overwhelming the system
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    Ok(())
}

#[tauri::command]
async fn fetch_page_title(url: String) -> Result<String, String> {
    println!("Fetching title for URL: {}", url);

    // Validate URL format
    if !url.starts_with("http://") && !url.starts_with("https://") {
        println!("Invalid URL format");
        return Err("URL must start with http:// or https://".to_string());
    }

    // Try to fetch page and extract title with timeout (async)
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .build()
        .map_err(|e| format!("Failed to create HTTP client: {}", e))?;

    match client.get(&url).send().await {
        Ok(response) => {
            println!("Got response with status: {}", response.status());

            if !response.status().is_success() {
                println!("Response not successful, falling back to domain");
                return extract_domain_name(&url);
            }

            match response.text().await {
                Ok(html_content) => {
                    println!("Got HTML content, length: {}", html_content.len());
                    let document = Html::parse_document(&html_content);

                    // Try to find <title> tag
                    if let Ok(title_selector) = Selector::parse("title") {
                        if let Some(title_element) = document.select(&title_selector).next() {
                            let title = title_element.text().collect::<String>().trim().to_string();
                            println!("Found title: {}", title);
                            if !title.is_empty() {
                                return Ok(title);
                            }
                        } else {
                            println!("No title element found");
                        }
                    } else {
                        println!("Failed to parse title selector");
                    }

                    // Fallback to domain name if no title found
                    println!("Falling back to domain name");
                    extract_domain_name(&url)
                }
                Err(e) => {
                    println!("Failed to get response text: {}", e);
                    extract_domain_name(&url)
                }
            }
        }
        Err(e) => {
            println!("Failed to fetch URL: {}", e);
            extract_domain_name(&url)
        }
    }
}

fn extract_domain_name(url: &str) -> Result<String, String> {
    // Parse URL and extract domain
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(domain) = parsed.host_str() {
            return Ok(domain.to_string());
        }
    }

    // Last fallback - return the URL itself
    Ok(url.to_string())
}

/// What a changed path in a watched project is: (version file, output). Only the part inside the project
/// counts, so a project under "D:\Output" or "my_v2" doesn't turn every change into an output or a version.
/// Output folders come first: render frames are named like versions ("SC01_v001_0001.png"), and counting
/// them as versions reloaded the versions, the tree and the whole project size twice a second while rendering
fn classify_watch_path(project_dir: &Path, path: &Path) -> (bool, bool) {
    let rel = path.strip_prefix(project_dir).unwrap_or(path);
    let is_output = rel.components().any(|c| {
        let part = c.as_os_str();
        part == "Render" || part == "Output"
    });
    if is_output {
        // Output lists only media. Existing non-media files under Render/Output (an .aep autosave, a script,
        // temp files) don't change it; a path that is gone or a folder may have held media, so it counts
        let is_media = path.file_name().and_then(|n| n.to_str()).map_or(false, is_output_media);
        return (false, is_media || !path.is_file());
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let is_blend1 = path.extension().and_then(|e| e.to_str()).map_or(false, |e| e.eq_ignore_ascii_case("blend1"));
    // "_v" followed by a digit, as file_naming::is_versioned
    let is_version = !is_blend1 && name.match_indices("_v")
        .any(|(i, _)| name.as_bytes().get(i + 2).map_or(false, u8::is_ascii_digit));
    (is_version, false)
}

#[cfg(test)]
mod watch_tests {
    use super::{classify_watch_path, is_same_or_parent};
    use std::path::Path;

    #[test]
    fn moves_that_touch_watched_folders() {
        let blender = Path::new(r"E:\Projects\Personal\Proj\Blender");
        // The project, the watched folder itself, the category: the watcher must let go
        assert!(is_same_or_parent(Path::new(r"E:\Projects\Personal\Proj"), blender));
        assert!(is_same_or_parent(Path::new(r"E:\Projects\Personal\Proj\Blender"), blender));
        assert!(is_same_or_parent(Path::new(r"E:\Projects\Personal"), blender));
        // Case, slashes and a trailing separator don't matter
        assert!(is_same_or_parent(Path::new("e:/projects/personal/proj/"), blender));
        // Inside the watched folder, another project, a prefix-only name: no
        assert!(!is_same_or_parent(Path::new(r"E:\Projects\Personal\Proj\Blender\SC01"), blender));
        assert!(!is_same_or_parent(Path::new(r"E:\Projects\Personal\Other"), blender));
        assert!(!is_same_or_parent(Path::new(r"E:\Projects\Personal\Pro"), blender));
        assert!(!is_same_or_parent(Path::new(""), blender));
    }

    /// Why deleting / renaming the open project failed: a directory can't be moved while a watch handle
    /// is open inside it. unwatch + configure (acknowledged in order) closes the handles synchronously
    #[test]
    fn watcher_handle_blocks_moving_project_until_released() {
        use notify_debouncer_mini::{new_debouncer, notify::{Config, RecursiveMode}};
        use std::time::Duration;

        let root = std::env::temp_dir().join(format!("nullspace_watch_move_{}", uuid::Uuid::new_v4().simple()));
        let project = root.join("Proj");
        let moved = root.join("ProjMoved");
        let blender = project.join("Blender");
        std::fs::create_dir_all(&blender).expect("dir");
        std::fs::write(blender.join("a.txt"), b"x").expect("write");

        let mut debouncer = new_debouncer(Duration::from_millis(500), |_| {}).expect("debouncer");
        debouncer.watcher().watch(&blender, RecursiveMode::Recursive).expect("watch");

        assert!(std::fs::rename(&project, &moved).is_err(), "moving a folder with a watched subfolder must fail");

        debouncer.watcher().unwatch(&blender).expect("unwatch");
        let _ = debouncer.watcher().configure(Config::default());
        std::fs::rename(&project, &moved).expect("released watch: the move goes through");

        drop(debouncer);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn classify(path: &str) -> (bool, bool) {
        classify_watch_path(Path::new(r"E:\P\Proj"), Path::new(path))
    }

    #[test]
    fn render_frames_are_outputs_not_versions() {
        assert_eq!(classify(r"E:\P\Proj\Blender\SC01\Render\Preview\PROJ_SC01_v001_0001.png"), (false, true));
        assert_eq!(classify(r"E:\P\Proj\AfterEffects\Output\PROJ_v003.mp4"), (false, true));
    }

    #[test]
    fn existing_non_media_under_render_does_not_reload_outputs() {
        let project = std::env::temp_dir().join(format!("nullspace_watch_test_{}", uuid::Uuid::new_v4().simple()));
        let render = project.join("Blender").join("Render").join("Final").join("BREAKDOWN");
        std::fs::create_dir_all(&render).expect("dir");
        for name in ["comp.aep", "comp_v2_build.jsx", "shot.0001.exr"] {
            std::fs::write(render.join(name), b"x").expect("write");
        }
        let classify_in = |p: &Path| classify_watch_path(&project, p);

        // Existing project file / script: neither an output nor a version (despite "_v2" in the name)
        assert_eq!(classify_in(&render.join("comp.aep")), (false, false));
        assert_eq!(classify_in(&render.join("comp_v2_build.jsx")), (false, false));
        // Media, a deleted file and a folder still reload Output
        assert_eq!(classify_in(&render.join("shot.0001.exr")), (false, true));
        assert_eq!(classify_in(&render.join("deleted.aep")), (false, true));
        assert_eq!(classify_in(&render), (false, true));
        let _ = std::fs::remove_dir_all(&project);
    }

    #[test]
    fn version_files_by_name() {
        assert_eq!(classify(r"E:\P\Proj\Blender\SC01\PROJ_SC01_SH010_v001.blend"), (true, false));
        assert_eq!(classify(r"E:\P\Proj\Blender\PROJ_v010_TEST.blend"), (true, false));
        assert_eq!(classify(r"E:\P\Proj\Blender\PROJ_v002.blend@"), (true, false));
        assert_eq!(classify(r"E:\P\Proj\Blender\PROJ_v002.blend1"), (false, false));
        assert_eq!(classify(r"E:\P\Proj\Blender\Tex\vintage_view.png"), (false, false));
    }

    #[test]
    fn folders_above_the_project_dont_count() {
        let p = |s: &str| classify_watch_path(Path::new(r"D:\Output\my_v2"), Path::new(s));
        assert_eq!(p(r"D:\Output\my_v2\Blender\notes.txt"), (false, false));
        assert_eq!(p(r"D:\Output\my_v2\Blender\PROJ_v001.blend"), (true, false));
        assert_eq!(p(r"D:\Output\my_v2\Blender\Render\f_0001.exr"), (false, true));
    }
}

#[tauri::command]
async fn start_watching_project(
    app_handle: tauri::AppHandle,
    project_path: String,
    auto_delete_backups: bool,
) -> Result<(), String> {
    // Replace the old watcher (it finishes closing its folders on its own thread)
    let mut guard = WATCHER_HANDLE.lock();
    retire_watcher(guard.take());
    *guard = Some(spawn_watcher(app_handle, project_path, auto_delete_backups));
    Ok(())
}

/// Folders of a project the watcher holds open: software folders, _GlobalAssets, _GlobalCompose,
/// Render and AfterEffects/Output — those that exist now
fn watched_project_dirs(project_dir: &Path) -> Vec<PathBuf> {
    SOFTWARE_FOLDERS
        .iter()
        .chain(["_GlobalAssets", "_GlobalCompose", "Render"].iter())
        .map(|folder| project_dir.join(folder))
        .chain(std::iter::once(project_dir.join("AfterEffects").join("Output")))
        .filter(|dir| dir.exists())
        .collect()
}

fn spawn_watcher(app_handle: tauri::AppHandle, project_path: String, auto_delete_backups: bool) -> WatcherHandle {
    let watched = watched_project_dirs(Path::new(&project_path));
    let watched_clone = watched.clone();

    // Create shutdown signal
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_clone = shutdown.clone();

    // Spawn watcher thread
    let app = app_handle.clone();
    let project_path_clone = project_path.clone();

    let thread = std::thread::spawn(move || {
        // Create debouncer (500ms - balance between grouping events and responsiveness)
        let mut debouncer = match new_debouncer(
            Duration::from_millis(500),
            move |res: DebounceEventResult| {
                match res {
                    Ok(events) => {
                        let mut has_version_changes = false;
                        let mut has_output_changes = false;

                        // Collect all changes in batch
                        for event in events {
                            if let Some(path) = event.path.to_str() {
                                // UE writes thousands of cache files inside its project — not versions, not outputs
                                if path.contains("\\UnrealEngine\\_Project\\") || path.contains("/UnrealEngine/_Project/") {
                                    continue;
                                }
                                let (is_version_file, is_output_file) =
                                    classify_watch_path(Path::new(&project_path_clone), &event.path);

                                if is_output_file {
                                    has_output_changes = true;
                                } else if is_version_file {
                                    has_version_changes = true;
                                }
                            }
                        }

                        // Clean up backup files only if version files changed
                        if has_version_changes {
                            let project_dir = PathBuf::from(&project_path_clone);
                            let software_folders = SOFTWARE_FOLDERS;

                            if auto_delete_backups {
                                for software_folder in &software_folders {
                                    let software_dir = project_dir.join(software_folder);
                                    if software_dir.exists() {
                                        for entry in WalkDir::new(&software_dir).max_depth(2).into_iter().flatten() {
                                            if entry.file_type().is_file() {
                                                let file_path = entry.path();
                                                let is_blend1 = file_path.extension()
                                                    .and_then(|e| e.to_str())
                                                    .map_or(false, |e| e.eq_ignore_ascii_case("blend1"));
                                                if is_blend1 {
                                                    let _ = fs::remove_file(file_path);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Also clean backup files from _GlobalAssets
                        if has_version_changes && auto_delete_backups {
                            let assets_dir = PathBuf::from(&project_path_clone).join("_GlobalAssets");
                            if assets_dir.exists() {
                                for entry in WalkDir::new(&assets_dir).max_depth(2).into_iter().flatten() {
                                    if entry.file_type().is_file() {
                                        let file_path = entry.path();
                                        let is_blend1 = file_path.extension()
                                            .and_then(|e| e.to_str())
                                            .map_or(false, |e| e.eq_ignore_ascii_case("blend1"));
                                        if is_blend1 {
                                            let _ = fs::remove_file(file_path);
                                        }
                                    }
                                }
                            }
                        }

                        // Emit events without throttling (debounce provides protection)
                        if has_version_changes {
                            let _ = app.emit_all("version-changed", ());
                        }

                        if has_output_changes {
                            let _ = app.emit_all("output-changed", ());
                        }
                    }
                    Err(e) => println!("Watch error: {:?}", e),
                }
            },
        ) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("Failed to create debouncer: {}", e);
                return;
            }
        };

        for dir in &watched_clone {
            let _ = debouncer.watcher().watch(dir, RecursiveMode::Recursive);
        }

        // Loop with shutdown check
        while !shutdown_clone.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }

        // Close the folder handles before the thread ends: notify answers `configure` only after it has
        // processed the `unwatch` calls before it, so once this returns nothing in the project is open
        for dir in &watched_clone {
            let _ = debouncer.watcher().unwatch(dir);
        }
        let _ = debouncer.watcher().configure(notify_debouncer_mini::notify::Config::default());
    });

    WatcherHandle { shutdown, thread, watched, app: app_handle, project_path, auto_delete_backups }
}

/// Signals a watcher to stop without waiting; its thread is kept so a folder move can wait for it
fn retire_watcher(handle: Option<WatcherHandle>) {
    if let Some(handle) = handle {
        handle.shutdown.store(true, Ordering::Relaxed);
        let mut retiring = RETIRING_WATCHERS.lock();
        retiring.retain(|thread| !thread.is_finished());
        retiring.push(handle.thread);
    }
}

#[tauri::command]
async fn stop_watching_project() -> Result<(), String> {
    // Doesn't wait: the thread reads the flag every 100 ms and exits on its own
    retire_watcher(WATCHER_HANDLE.lock().take());
    Ok(())
}

/// A watcher stopped for a folder move, restarted afterwards with the same settings
struct PausedWatcher {
    app: tauri::AppHandle,
    project_path: String,
    auto_delete_backups: bool,
}

/// `path` is `dir` or one of its parent folders (Windows paths compare case-insensitively)
fn is_same_or_parent(path: &Path, dir: &Path) -> bool {
    let lower = |p: &Path| -> Vec<String> {
        let normalized = p.to_string_lossy().replace('/', "\\");
        Path::new(normalized.trim_end_matches('\\'))
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let p = lower(path);
    let d = lower(dir);
    !p.is_empty() && p.len() <= d.len() && d[..p.len()] == p[..]
}

/// Before moving folders (Recycle Bin, rename): Windows refuses to move a folder while a handle inside it
/// is open ("access denied" / "You need administrator permission"). Stops the watcher if it holds one of
/// the moved folders or a folder inside them, and waits until every watcher thread has closed its handles.
/// Blocking (≤ ~100 ms): call from a blocking thread
fn release_watcher_for(moved: &[PathBuf]) -> Option<PausedWatcher> {
    let paused = {
        let mut guard = WATCHER_HANDLE.lock();
        let holds_moved = guard.as_ref().map_or(false, |handle| {
            moved.iter().any(|m| handle.watched.iter().any(|dir| is_same_or_parent(m, dir)))
        });
        if holds_moved { guard.take() } else { None }
    };

    let paused = paused.map(|handle| {
        handle.shutdown.store(true, Ordering::Relaxed);
        let _ = handle.thread.join();
        PausedWatcher { app: handle.app, project_path: handle.project_path, auto_delete_backups: handle.auto_delete_backups }
    });

    // Watchers replaced or stopped moments ago may still be closing their folders
    let retiring: Vec<_> = RETIRING_WATCHERS.lock().drain(..).collect();
    for thread in retiring {
        let _ = thread.join();
    }
    paused
}

/// After the move: watches the project again if it is still there and nothing else started a watcher
/// meanwhile, then asks the UI to re-read what may have changed while the watcher was off.
/// A moved project (renamed, deleted) is left alone: the UI starts a watcher for its new path
fn resume_watcher(paused: Option<PausedWatcher>) {
    let Some(paused) = paused else { return };
    if !Path::new(&paused.project_path).is_dir() {
        return;
    }
    let app = paused.app.clone();
    {
        let mut guard = WATCHER_HANDLE.lock();
        if guard.is_some() {
            return;
        }
        *guard = Some(spawn_watcher(paused.app, paused.project_path, paused.auto_delete_backups));
    }
    let _ = app.emit_all("output-changed", ());
    let _ = app.emit_all("version-changed", ());
}

/// Runs a folder move with the project watcher released (see `release_watcher_for`)
fn with_watcher_released<T>(moved: &[PathBuf], operation: impl FnOnce() -> T) -> T {
    let paused = release_watcher_for(moved);
    let result = operation();
    resume_watcher(paused);
    result
}

#[tauri::command]
fn save_feedback(feedback: String, app_handle: tauri::AppHandle) -> Result<(), String> {
    // Get app data directory
    let app_dir = tauri::api::path::app_data_dir(&tauri::Config::default())
        .ok_or_else(|| "Failed to get app data directory".to_string())?;

    // Create directory if it doesn't exist
    fs::create_dir_all(&app_dir)
        .map_err(|e| format!("Failed to create app directory: {}", e))?;

    let feedback_path = app_dir.join("feedback.txt");

    // Get app version from package info
    let version = app_handle.package_info().version.to_string();
    let app_name = app_handle.package_info().name.clone();

    // Collect system information
    // Memory and CPU model only, no process list
    let mut sys = System::new();
    sys.refresh_memory();
    sys.refresh_cpu_specifics(CpuRefreshKind::new());

    let os_version = System::long_os_version().unwrap_or_else(|| "Unknown".to_string());
    let kernel_version = System::kernel_version().unwrap_or_else(|| "Unknown".to_string());
    let hostname = System::host_name().unwrap_or_else(|| "Unknown".to_string());
    let total_memory = sys.total_memory() / 1024 / 1024; // Convert to MB
    let used_memory = sys.used_memory() / 1024 / 1024;
    let cpu_count = sys.cpus().len();
    let cpu_brand = sys.cpus().first().map(|cpu| cpu.brand()).unwrap_or("Unknown");

    // Read existing feedback
    let existing = fs::read_to_string(&feedback_path).unwrap_or_default();

    // Append new feedback with timestamp and system info
    let timestamp = Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let metadata = format!(
        "Timestamp: {}\n\
        App Name: {}\n\
        App Version: {}\n\
        OS: {}\n\
        Kernel: {}\n\
        Hostname: {}\n\
        CPU: {} ({} cores)\n\
        Memory: {} MB / {} MB\n",
        timestamp,
        app_name,
        version,
        os_version,
        kernel_version,
        hostname,
        cpu_brand,
        cpu_count,
        used_memory,
        total_memory
    );

    let new_entry = format!(
        "\n================================================================================\n\
        USER FEEDBACK:\n{}\n\n\
        SYSTEM METADATA:\n{}\
        ================================================================================\n",
        feedback,
        metadata
    );
    let updated = existing + &new_entry;

    // Write back to file
    fs::write(&feedback_path, updated)
        .map_err(|e| format!("Failed to write feedback: {}", e))?;

    Ok(())
}

#[tauri::command]
fn save_project_file(project_path: String, filename: String, contents: Vec<u8>) -> Result<String, String> {
    use std::path::PathBuf;

    let project_dir = PathBuf::from(&project_path);

    // Validate that the project directory exists
    if !project_dir.exists() {
        return Err(format!("Project directory does not exist: {}", project_path));
    }

    // Create the full file path
    let file_path = project_dir.join(&filename);

    // Write the file
    fs::write(&file_path, contents)
        .map_err(|e| format!("Failed to write file: {}", e))?;

    Ok(filename)
}

fn resolve_attachment_path(project_path: &str, subdir: &str, filename: &str) -> Result<PathBuf, String> {
    let mut dest_dir = PathBuf::from(project_path).join("_attachments");
    for part in subdir.split('/') {
        if !part.is_empty() { dest_dir = dest_dir.join(part); }
    }
    fs::create_dir_all(&dest_dir).map_err(|e| format!("create_dir_all: {}", e))?;

    let base = dest_dir.join(filename);
    if !base.exists() { return Ok(base); }

    let stem = Path::new(filename).file_stem().unwrap_or_default().to_string_lossy().to_string();
    let ext = Path::new(filename).extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for i in 2u32..1000 {
        let candidate = dest_dir.join(format!("{}_{}{}", stem, i, ext));
        if !candidate.exists() { return Ok(candidate); }
    }
    Err("Too many conflicting filenames".into())
}

#[tauri::command]
fn copy_attachment(src_path: String, project_path: String, subdir: String, filename: String) -> Result<String, String> {
    let dest = resolve_attachment_path(&project_path, &subdir, &filename)?;
    fs::copy(&src_path, &dest).map_err(|e| format!("copy: {}", e))?;
    Ok(dest.to_string_lossy().replace('\\', "/"))
}

#[tauri::command]
fn save_attachment_bytes(bytes: Vec<u8>, project_path: String, subdir: String, filename: String) -> Result<String, String> {
    let dest = resolve_attachment_path(&project_path, &subdir, &filename)?;
    fs::write(&dest, &bytes).map_err(|e| format!("write: {}", e))?;
    Ok(dest.to_string_lossy().replace('\\', "/"))
}

#[tauri::command]
fn paste_clipboard_image(project_path: String, subdir: String, filename: String) -> Result<String, String> {
    let mut clipboard = arboard::Clipboard::new()
        .map_err(|e| format!("clipboard init: {}", e))?;
    let img_data = clipboard.get_image()
        .map_err(|e| format!("no image in clipboard: {}", e))?;

    let img = image::RgbaImage::from_raw(
        img_data.width as u32,
        img_data.height as u32,
        img_data.bytes.into_owned(),
    ).ok_or("failed to construct image from clipboard data")?;

    let dest = resolve_attachment_path(&project_path, &subdir, &filename)?;
    img.save_with_format(&dest, image::ImageFormat::Png)
        .map_err(|e| format!("save png: {}", e))?;

    Ok(dest.to_string_lossy().replace('\\', "/"))
}

#[tauri::command]
fn get_clipboard_file_path() -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        };
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
        const CF_HDROP: u32 = 15;
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP).is_err() {
                return Err("no CF_HDROP".into());
            }
            OpenClipboard(HWND(0)).map_err(|e| format!("OpenClipboard: {e}"))?;
            let result = (|| -> Result<String, String> {
                let handle = GetClipboardData(CF_HDROP)
                    .map_err(|e| format!("GetClipboardData: {e}"))?;
                let hdrop = HDROP(handle.0);
                let n = DragQueryFileW(hdrop, 0, None);
                if n == 0 { return Err("empty drop".into()); }
                let mut buf = vec![0u16; n as usize + 1];
                DragQueryFileW(hdrop, 0, Some(&mut buf));
                Ok(String::from_utf16_lossy(&buf[..n as usize]).replace('\\', "/"))
            })();
            let _ = CloseClipboard();
            result
        }
    }
    #[cfg(not(target_os = "windows"))]
    Err("not supported".into())
}

#[tauri::command]
fn read_feedback() -> Result<String, String> {
    // Get app data directory
    let app_dir = tauri::api::path::app_data_dir(&tauri::Config::default())
        .ok_or_else(|| "Failed to get app data directory".to_string())?;

    let feedback_path = app_dir.join("feedback.txt");

    // Read feedback file
    let content = fs::read_to_string(&feedback_path)
        .unwrap_or_default();

    // Extract only user feedback text (everything between "USER FEEDBACK:" and "SYSTEM METADATA:")
    let mut user_feedbacks = Vec::new();
    for section in content.split("================================================================================") {
        if section.contains("USER FEEDBACK:") {
            if let Some(user_part) = section.split("USER FEEDBACK:").nth(1) {
                if let Some(feedback_text) = user_part.split("SYSTEM METADATA:").next() {
                    user_feedbacks.push(feedback_text.trim());
                }
            }
        }
    }

    Ok(user_feedbacks.join("\n\n---\n\n"))
}

#[tauri::command]
fn read_feedback_full() -> Result<String, String> {
    // Get app data directory
    let app_dir = tauri::api::path::app_data_dir(&tauri::Config::default())
        .ok_or_else(|| "Failed to get app data directory".to_string())?;

    let feedback_path = app_dir.join("feedback.txt");

    // Read full feedback file with all metadata
    fs::read_to_string(&feedback_path)
        .or_else(|_| Ok::<String, String>(String::new()))
}

// ==================== WAL (Write-Ahead Log) Utility Functions ====================

/// Create a new WAL file for a rename operation
fn create_wal(project_path: &str, operation_type: &str) -> Result<RenameWAL, String> {
    let wal = RenameWAL {
        operation_type: operation_type.to_string(),
        timestamp: Utc::now().to_rfc3339(),
        project_path: project_path.to_string(),
        operations: Vec::new(),
    };

    let wal_path = Path::new(project_path).join(".nulls").join("rename_wal.json");
    fs::create_dir_all(wal_path.parent().unwrap())
        .map_err(|e| format!("Failed to create WAL directory: {}", e))?;

    let json = serde_json::to_string_pretty(&wal)
        .map_err(|e| format!("Failed to serialize WAL: {}", e))?;
    fs::write(&wal_path, json)
        .map_err(|e| format!("Failed to write WAL: {}", e))?;

    Ok(wal)
}

/// Save current WAL state to disk
fn save_wal(wal: &RenameWAL) -> Result<(), String> {
    let wal_path = Path::new(&wal.project_path).join(".nulls").join("rename_wal.json");
    let json = serde_json::to_string_pretty(wal)
        .map_err(|e| format!("Failed to serialize WAL: {}", e))?;
    fs::write(&wal_path, json)
        .map_err(|e| format!("Failed to write WAL: {}", e))?;
    Ok(())
}

/// Perform a file rename operation with WAL tracking
fn rename_with_wal(wal: &mut RenameWAL, old_path: &Path, new_path: &Path) -> Result<(), String> {
    // 1. Add operation to WAL (not completed yet)
    wal.operations.push(RenameOperation {
        old_path: old_path.to_string_lossy().to_string(),
        new_path: new_path.to_string_lossy().to_string(),
        completed: false,
    });
    save_wal(wal)?;

    // 2. Perform the rename operation
    fs::rename(old_path, new_path)
        .map_err(|e| format!("Failed to rename {} -> {}: {}",
            old_path.display(), new_path.display(), e))?;

    // 3. Mark as completed in WAL
    if let Some(last_op) = wal.operations.last_mut() {
        last_op.completed = true;
    }
    save_wal(wal)?;

    Ok(())
}

/// Rollback all completed operations from WAL (in reverse order)
fn rollback_from_wal(wal: &RenameWAL) -> Result<(), String> {
    println!("⚠️  Rolling back {} operations...", wal.operations.len());

    // Rollback in reverse order, only completed operations
    for op in wal.operations.iter().rev() {
        if op.completed {
            println!("  ↩️  Reverting: {} -> {}", op.new_path, op.old_path);
            // Ignore errors during rollback - file might not exist or already reverted
            let _ = fs::rename(&op.new_path, &op.old_path);
        }
    }

    Ok(())
}

/// Delete WAL file and .nulls folder after successful operation
fn delete_wal(wal: &RenameWAL) -> Result<(), String> {
    let nulls_dir = Path::new(&wal.project_path).join(".nulls");
    let wal_path = nulls_dir.join("rename_wal.json");
    if wal_path.exists() {
        fs::remove_file(&wal_path)
            .map_err(|e| format!("Failed to delete WAL: {}", e))?;
    }
    // Remove .nulls directory if empty
    if nulls_dir.exists() {
        let _ = fs::remove_dir(&nulls_dir); // Ignore error if not empty
    }
    Ok(())
}

/// Check for and recover from incomplete WAL operations on project open
fn check_and_recover_wal(project_path: &str) -> Result<(), String> {
    let wal_path = Path::new(project_path).join(".nulls").join("rename_wal.json");

    if wal_path.exists() {
        println!("🔧 Found incomplete WAL operation, recovering...");

        let json = fs::read_to_string(&wal_path)
            .map_err(|e| format!("Failed to read WAL: {}", e))?;
        let wal: RenameWAL = serde_json::from_str(&json)
            .map_err(|e| format!("Failed to parse WAL: {}", e))?;

        // Rollback incomplete operation
        rollback_from_wal(&wal)?;

        // Delete WAL after recovery
        fs::remove_file(&wal_path)
            .map_err(|e| format!("Failed to delete WAL after recovery: {}", e))?;

        println!("✅ Successfully recovered from incomplete {} operation", wal.operation_type);
    }

    Ok(())
}

/// Emit progress event to frontend
fn emit_progress(app_handle: &tauri::AppHandle, current: usize, total: usize) {
    let _ = app_handle.emit_all("rename-progress", RenameProgress {
        current: current as u32,
        total: total as u32,
    });
}

/// Format shot number with leading zeros (e.g., 1 -> "001")
fn format_shot_number(number: u32) -> String {
    format!("{:03}", number)
}

// ==================== End of WAL Utilities ====================

// Helper function to find shot files matching a pattern
fn find_shot_files(project_path: &PathBuf, project_name: &str, scene_name: &str, shot_number: u32) -> Result<Vec<PathBuf>, String> {
    // Build shot pattern using file_naming module: PROJECT_SCENE_SHOT_
    let shot_pattern = file_naming::FileNameComponents::shot_pattern(
        project_name,
        scene_name,
        shot_number
    );
    let mut found_files = Vec::new();

    println!("🔍 Looking for files with pattern: {}", shot_pattern);

    let software_folders = SCENE_SOFTWARE_FOLDERS;

    for software_folder in software_folders {
        let software_dir = project_path.join(software_folder);
        if !software_dir.exists() {
            continue;
        }

        for entry in WalkDir::new(&software_dir).max_depth(2).into_iter().flatten() {
            if entry.file_type().is_file() {
                let file_name = entry.file_name();
                let file_name_str = file_name.to_string_lossy();

                // Check if file matches shot pattern and is versioned
                if file_name_str.contains(&shot_pattern) && file_naming::FileNameComponents::is_versioned(&file_name_str) {
                    println!("✓ Found matching file: {}", file_name_str);
                    found_files.push(entry.path().to_path_buf());
                }
            }
        }
    }

    println!("📦 Total files found: {}", found_files.len());
    Ok(found_files)
}

#[tauri::command]
async fn check_shot_files_accessible(project_path: String, shot_number: u32) -> Result<bool, String> {
    let project_dir = PathBuf::from(&project_path);

    // Get project name and scene name from metadata
    let metadata_path = project_dir.join(".project-metadata.json");
    let (project_name, scene_name) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find the shot to get its scene
            let shot = project.shots
                .and_then(|shots| shots.into_iter().find(|s| s.number == shot_number))
                .ok_or("Shot not found")?;

            // Find the scene by ID (if shot has a scene)
            let scene_name = if let Some(scene_id) = &shot.scene_id {
                project.scenes
                    .and_then(|scenes| scenes.into_iter().find(|s| s.id == *scene_id))
                    .map(|scene| scene.name)
                    .ok_or("Scene not found for shot")?
            } else {
                // Shots-only mode: no scene
                String::new()
            };

            (project.name, scene_name)
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Find all files matching the shot number
    let files = find_shot_files(&project_dir, &project_name, &scene_name, shot_number)?;

    if files.is_empty() {
        return Ok(true); // No files to check, safe to rename
    }

    // Check if any file is locked by trying to open it with write access
    for file_path in files {
        match fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
        {
            Ok(_) => {
                // File is accessible
                continue;
            }
            Err(_) => {
                // File is locked or inaccessible
                return Ok(false);
            }
        }
    }

    Ok(true)
}

#[tauri::command]
async fn rename_shot_files(
    app_handle: tauri::AppHandle,
    project_path: String,
    shot_id: String,
    new_shot_number: u32
) -> Result<u32, String> {
    let project_dir = PathBuf::from(&project_path);

    // Get project name, scene name and old shot number from metadata
    let metadata_path = project_dir.join(".project-metadata.json");
    let (project_name, scene_name, old_shot_number) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find the shot by ID (not by number!)
            let shot = project.shots
                .and_then(|shots| shots.into_iter().find(|s| s.id == shot_id))
                .ok_or("Shot not found")?;

            // Find the scene by ID (if shot has a scene)
            let scene_name = if let Some(scene_id) = &shot.scene_id {
                project.scenes
                    .and_then(|scenes| scenes.into_iter().find(|s| s.id == *scene_id))
                    .map(|scene| scene.name)
                    .ok_or("Scene not found for shot")?
            } else {
                // Shots-only mode: no scene
                String::new()
            };

            (project.name, scene_name, shot.number)
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Find all files with old shot number
    let files = find_shot_files(&project_dir, &project_name, &scene_name, old_shot_number)?;

    if files.is_empty() {
        return Ok(0); // No files to rename
    }

    // Create WAL for transaction safety
    let mut wal = create_wal(&project_path, "rename_shot")?;
    let total = files.len();
    let mut renamed_count = 0u32;

    // Rename each file using file_naming module with WAL tracking
    for (index, file_path) in files.iter().enumerate() {
        if let Some(file_name) = file_path.file_name() {
            let file_name_str = file_name.to_string_lossy();

            // Parse the file name
            if let Some(mut components) = file_naming::FileNameComponents::parse(&file_name_str) {
                // Update shot number
                components.shot_number = new_shot_number;

                // Build new file name
                let new_file_name = components.build();

                if let Some(parent) = file_path.parent() {
                    let new_file_path = parent.join(&new_file_name);

                    // Rename the file with WAL tracking
                    match rename_with_wal(&mut wal, &file_path, &new_file_path) {
                        Ok(_) => {
                            renamed_count += 1;
                            println!("✓ Renamed: {} -> {}", file_name_str, new_file_name);

                            // Emit progress to frontend
                            emit_progress(&app_handle, index + 1, total);
                        }
                        Err(e) => {
                            // Rollback on error
                            println!("❌ Error renaming file, rolling back...");
                            rollback_from_wal(&wal)?;
                            delete_wal(&wal)?;
                            return Err(e);
                        }
                    }
                }
            }
        }
    }

    // Delete WAL after successful completion
    delete_wal(&wal)?;
    println!("✅ Successfully renamed {} files", renamed_count);

    Ok(renamed_count)
}

#[tauri::command]
async fn rename_shot_thumbnails(
    app_handle: tauri::AppHandle,
    project_path: String,
    shot_id: String,
    new_shot_number: u32,
) -> Result<u32, String> {
    let project_dir = Path::new(&project_path);
    let thumbnails_dir = project_dir.join(".thumbnails");
    let mut found_thumbnails = Vec::new();

    // Scene number and old shot number from metadata (called before the store saves the new number)
    let metadata_path = project_dir.join(".project-metadata.json");
    let (scene_number, old_shot_number) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find the shot by ID (not by number!)
            let shot = project.shots
                .and_then(|shots| shots.into_iter().find(|s| s.id == shot_id))
                .ok_or("Shot not found")?;

            let scene_number = shot.scene_id.as_ref()
                .and_then(|scene_id| project.scenes
                    .and_then(|scenes| scenes.into_iter().find(|s| s.id == *scene_id)))
                .map(|scene| scene.number)
                .unwrap_or(0);

            (scene_number, shot.number)
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Shot previews: .thumbnails/scene{N}/shot{number}_<timestamp>.<ext> (written by set_shot_preview).
    // Left under the old number, a later preview or deletion of the new shot with that number would erase it
    let old_prefix = format!("shot{}_", format_shot_number(old_shot_number));
    if let Ok(entries) = fs::read_dir(thumbnails_dir.join(format!("scene{:03}", scene_number))) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_file()).unwrap_or(false)
                && entry.file_name().to_string_lossy().starts_with(&old_prefix)
            {
                found_thumbnails.push(entry.path());
            }
        }
    }

    if found_thumbnails.is_empty() {
        return Ok(0); // No thumbnails to rename
    }

    // Create WAL for transaction safety
    let mut wal = create_wal(&project_path, "rename_shot_thumbnails")?;
    let total = found_thumbnails.len();
    let mut renamed_count = 0u32;

    // Rename each thumbnail with WAL tracking
    for (index, thumb_path) in found_thumbnails.iter().enumerate() {
        let file_name = thumb_path.file_name().unwrap().to_string_lossy();
        let new_pattern = format!("shot{}_", format_shot_number(new_shot_number));
        let new_name = file_name.replacen(&old_prefix, &new_pattern, 1);
        let new_path = thumb_path.with_file_name(new_name.as_str());

        match rename_with_wal(&mut wal, thumb_path, &new_path) {
            Ok(_) => {
                renamed_count += 1;
                println!("✓ Renamed thumbnail: {} -> {}", file_name, new_name);
                emit_progress(&app_handle, index + 1, total);
            }
            Err(e) => {
                println!("❌ Error renaming thumbnail, rolling back...");
                rollback_from_wal(&wal)?;
                delete_wal(&wal)?;
                return Err(e);
            }
        }
    }

    delete_wal(&wal)?;
    println!("✅ Successfully renamed {} thumbnails", renamed_count);

    Ok(renamed_count)
}

#[tauri::command]
async fn count_shot_files(
    project_path: String,
    shot_id: String,
) -> Result<SceneFileCount, String> {
    let project_dir = PathBuf::from(&project_path);

    // Read metadata to find the shot by ID
    let metadata_path = project_dir.join(".project-metadata.json");
    let (project_name, scene_name, scene_number, shot_number) = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            // Find the shot by ID
            let shot = project.shots
                .and_then(|shots| shots.into_iter().find(|s| s.id == shot_id))
                .ok_or("Shot not found")?;

            // Find the scene by ID (if shot has a scene)
            let scene = shot.scene_id.as_ref().and_then(|scene_id| project.scenes
                .and_then(|scenes| scenes.into_iter().find(|s| s.id == *scene_id)));
            let (scene_name, scene_number) = scene.map(|s| (s.name, s.number)).unwrap_or_default();

            (project.name, scene_name, scene_number, shot.number)
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // The files rename_shot_files would rename
    let version_files = find_shot_files(&project_dir, &project_name, &scene_name, shot_number)?.len() as u32;

    // Shot previews: .thumbnails/scene{N}/shot{number}_*
    let thumbnail_prefix = format!("shot{}_", format_shot_number(shot_number));
    let thumbnails = fs::read_dir(project_dir.join(".thumbnails").join(format!("scene{:03}", scene_number)))
        .map(|entries| entries.flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&thumbnail_prefix))
            .count() as u32)
        .unwrap_or(0);

    Ok(SceneFileCount {
        version_files,
        thumbnails,
    })
}

// ==================== Asset File Commands ====================

#[tauri::command]
async fn count_asset_files(
    project_path: String,
    asset_name: String,
) -> Result<SceneFileCount, String> {
    let project_dir = Path::new(&project_path);
    let asset_dir = project_dir.join("_GlobalAssets");
    let thumbnails_dir = project_dir.join(".thumbnails");
    let pattern = format!("_ASSET_{}_", asset_name.to_uppercase());

    let mut version_files = 0u32;
    let mut thumbnails = 0u32;

    // Count version files in _GlobalAssets (flat directory)
    if asset_dir.exists() {
        if let Ok(entries) = fs::read_dir(&asset_dir) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_file() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.contains(&pattern) {
                            version_files += 1;
                        }
                    }
                }
            }
        }
    }

    // Count thumbnails (walk .thumbnails subdirectories)
    if thumbnails_dir.exists() {
        for entry in WalkDir::new(&thumbnails_dir).into_iter().flatten() {
            if entry.file_type().is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.contains(&pattern) {
                    thumbnails += 1;
                }
            }
        }
    }

    Ok(SceneFileCount { version_files, thumbnails })
}

#[tauri::command]
async fn delete_asset_files(
    window: tauri::Window,
    project_path: String,
    asset_name: String,
) -> Result<u32, String> {
    trash_asset_files(project_path, asset_name, owner_hwnd(&window)).await
}

async fn trash_asset_files(project_path: String, asset_name: String, owner: isize) -> Result<u32, String> {
    let project_dir = Path::new(&project_path);
    let asset_dir = project_dir.join("_GlobalAssets");
    let thumbnails_dir = project_dir.join(".thumbnails");
    let pattern = format!("_ASSET_{}_", asset_name.to_uppercase());
    let mut to_trash: Vec<PathBuf> = Vec::new();

    if asset_dir.exists() {
        if let Ok(entries) = fs::read_dir(&asset_dir) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_file() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.contains(&pattern) {
                            to_trash.push(entry.path());
                        }
                    }
                }
            }
        }
    }

    // Asset versions go to the Recycle Bin in one operation; thumbnails below are a cache
    let deleted_count = to_trash.len() as u32;
    let to_trash = trash::paths_inside(project_dir, &to_trash)?;
    trash_paths(to_trash, owner).await?;

    if thumbnails_dir.exists() {
        for entry in WalkDir::new(&thumbnails_dir).into_iter().flatten() {
            if entry.file_type().is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.contains(&pattern) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    Ok(deleted_count)
}

#[tauri::command]
async fn rename_asset_files(
    app_handle: tauri::AppHandle,
    project_path: String,
    old_asset_name: String,
    new_asset_name: String,
) -> Result<u32, String> {
    let project_dir = Path::new(&project_path);
    let asset_dir = project_dir.join("_GlobalAssets");
    let old_segment = format!("_ASSET_{}_", old_asset_name.to_uppercase());
    let new_segment = format!("_ASSET_{}_", new_asset_name.to_uppercase());

    if !asset_dir.exists() {
        return Ok(0);
    }

    // Collect matching files
    let mut files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(&asset_dir) {
        for entry in entries.flatten() {
            if let Ok(ft) = entry.file_type() {
                if ft.is_file() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.contains(&old_segment) {
                        files.push(entry.path());
                    }
                }
            }
        }
    }

    if files.is_empty() {
        return Ok(0);
    }

    let mut wal = create_wal(&project_path, "rename_asset")?;
    let total = files.len();
    let mut renamed_count = 0u32;

    for (index, file_path) in files.iter().enumerate() {
        let file_name = file_path.file_name().unwrap().to_string_lossy().to_string();
        let new_name = file_name.replace(&old_segment, &new_segment);
        let new_path = file_path.with_file_name(&new_name);

        match rename_with_wal(&mut wal, file_path, &new_path) {
            Ok(_) => {
                renamed_count += 1;
                println!("✓ Renamed asset file: {} -> {}", file_name, new_name);
                emit_progress(&app_handle, index + 1, total);
            }
            Err(e) => {
                println!("❌ Error renaming asset file, rolling back...");
                rollback_from_wal(&wal)?;
                delete_wal(&wal)?;
                return Err(e);
            }
        }
    }

    delete_wal(&wal)?;
    println!("✅ Successfully renamed {} asset files", renamed_count);
    Ok(renamed_count)
}

#[tauri::command]
async fn rename_asset_thumbnails(
    app_handle: tauri::AppHandle,
    project_path: String,
    old_asset_name: String,
    new_asset_name: String,
) -> Result<u32, String> {
    let project_dir = Path::new(&project_path);
    let thumbnails_dir = project_dir.join(".thumbnails");
    let old_segment = format!("_ASSET_{}_", old_asset_name.to_uppercase());
    let new_segment = format!("_ASSET_{}_", new_asset_name.to_uppercase());

    if !thumbnails_dir.exists() {
        return Ok(0);
    }

    let mut files: Vec<PathBuf> = Vec::new();
    for entry in WalkDir::new(&thumbnails_dir).into_iter().flatten() {
        if entry.file_type().is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.contains(&old_segment) {
                files.push(entry.path().to_path_buf());
            }
        }
    }

    if files.is_empty() {
        return Ok(0);
    }

    let mut wal = create_wal(&project_path, "rename_asset_thumbnails")?;
    let total = files.len();
    let mut renamed_count = 0u32;

    for (index, file_path) in files.iter().enumerate() {
        let file_name = file_path.file_name().unwrap().to_string_lossy().to_string();
        let new_name = file_name.replace(&old_segment, &new_segment);
        let new_path = file_path.with_file_name(&new_name);

        match rename_with_wal(&mut wal, file_path, &new_path) {
            Ok(_) => {
                renamed_count += 1;
                emit_progress(&app_handle, index + 1, total);
            }
            Err(e) => {
                rollback_from_wal(&wal)?;
                delete_wal(&wal)?;
                return Err(e);
            }
        }
    }

    delete_wal(&wal)?;
    Ok(renamed_count)
}

// ==================== End of Asset File Commands ====================

#[tauri::command]
async fn count_scene_files(
    project_path: String,
    scene_name: String,
) -> Result<SceneFileCount, String> {
    let project_dir = Path::new(&project_path);
    let mut version_files = 0u32;

    // Get project name from metadata
    let metadata_path = project_dir.join(".project-metadata.json");
    let _project_name = if let Ok(content) = fs::read_to_string(&metadata_path) {
        if let Ok(project) = serde_json::from_str::<Project>(&content) {
            project.name
        } else {
            return Err("Failed to parse project metadata".to_string());
        }
    } else {
        return Err("Project metadata not found".to_string());
    };

    // Count version files in software folders
    let software_folders = SCENE_SOFTWARE_FOLDERS;

    for software_folder in software_folders {
        let software_path = project_dir.join(software_folder);
        if !software_path.exists() {
            continue;
        }

        // Use WalkDir to recursively search for files
        for entry in WalkDir::new(&software_path).into_iter().flatten() {
            if entry.file_type().is_file() {
                if let Some(file_name) = entry.path().file_name() {
                    let file_name_str = file_name.to_string_lossy();
                    if let Some(components) = file_naming::FileNameComponents::parse(&file_name_str) {
                        if components.scene_name == scene_name {
                            version_files += 1;
                        }
                    }
                }
            }
        }
    }

    // Scene and shot previews are keyed by scene number (.thumbnails/scene{N}), not by name:
    // a rename never renames them, so there are no thumbnails to confirm
    Ok(SceneFileCount {
        version_files,
        thumbnails: 0,
    })
}

#[tauri::command]
async fn rename_scene_files(
    app_handle: tauri::AppHandle,
    project_path: String,
    old_scene_name: String,
    new_scene_name: String,
) -> Result<u32, String> {
    let project_dir = Path::new(&project_path);
    let mut files_to_rename = Vec::new();

    // Search for all files with old scene name
    let software_folders = SCENE_SOFTWARE_FOLDERS;

    for software_folder in software_folders {
        let software_path = project_dir.join(software_folder);
        if !software_path.exists() {
            continue;
        }

        for entry in WalkDir::new(&software_path).into_iter().flatten() {
            if entry.file_type().is_file() {
                if let Some(file_name) = entry.path().file_name() {
                    let file_name_str = file_name.to_string_lossy();
                    if let Some(components) = file_naming::FileNameComponents::parse(&file_name_str) {
                        if components.scene_name == old_scene_name {
                            files_to_rename.push(entry.path().to_path_buf());
                        }
                    }
                }
            }
        }
    }

    if files_to_rename.is_empty() {
        return Ok(0); // No files to rename
    }

    // Create WAL for transaction safety
    let mut wal = create_wal(&project_path, "rename_scene")?;
    let total = files_to_rename.len();
    let mut renamed_count = 0u32;

    // Rename each file with WAL tracking
    for (index, file_path) in files_to_rename.iter().enumerate() {
        let file_name = file_path.file_name().unwrap().to_string_lossy().to_string();

        if let Some(mut components) = file_naming::FileNameComponents::parse(&file_name) {
            // Update scene name
            components.scene_name = new_scene_name.clone();
            let new_file_name = components.build();
            let new_path = file_path.with_file_name(&new_file_name);

            match rename_with_wal(&mut wal, file_path, &new_path) {
                Ok(_) => {
                    renamed_count += 1;
                    println!("✓ Renamed: {} -> {}", file_name, new_file_name);
                    emit_progress(&app_handle, index + 1, total);
                }
                Err(e) => {
                    println!("❌ Error renaming file, rolling back...");
                    rollback_from_wal(&wal)?;
                    delete_wal(&wal)?;
                    return Err(e);
                }
            }
        }
    }

    delete_wal(&wal)?;
    println!("✅ Successfully renamed {} scene files", renamed_count);

    Ok(renamed_count)
}

/// Move a scene's previews (.thumbnails/scene{N}: the scene preview and its shot previews) when the scene
/// number changes. The store rewrites the preview paths in the same metadata update. Returns files moved
#[tauri::command]
async fn rename_scene_thumbnails(
    app_handle: tauri::AppHandle,
    project_path: String,
    old_scene_number: u32,
    new_scene_number: u32,
) -> Result<u32, String> {
    let thumbnails_dir = Path::new(&project_path).join(".thumbnails");
    let old_dir = thumbnails_dir.join(format!("scene{:03}", old_scene_number));
    let new_dir = thumbnails_dir.join(format!("scene{:03}", new_scene_number));

    if old_scene_number == new_scene_number || !old_dir.exists() {
        return Ok(0);
    }

    let files: Vec<PathBuf> = fs::read_dir(&old_dir)
        .map_err(|e| format!("Failed to read scene previews: {}", e))?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.path())
        .collect();

    // Usual case: the folder for the new number doesn't exist — move the folder in one step
    if !new_dir.exists() {
        fs::rename(&old_dir, &new_dir).map_err(|e| format!("Failed to move scene previews: {}", e))?;
        return Ok(files.len() as u32);
    }

    // A leftover folder for that number exists: move the files into it one by one, with rollback
    let mut wal = create_wal(&project_path, "rename_scene_thumbnails")?;
    let total = files.len();
    for (index, file_path) in files.iter().enumerate() {
        let new_path = new_dir.join(file_path.file_name().unwrap());
        if let Err(e) = rename_with_wal(&mut wal, file_path, &new_path) {
            rollback_from_wal(&wal)?;
            delete_wal(&wal)?;
            return Err(e);
        }
        emit_progress(&app_handle, index + 1, total);
    }
    delete_wal(&wal)?;
    let _ = fs::remove_dir(&old_dir);
    Ok(total as u32)
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct OutputFile {
    name: String,
    path: String,
    software: String,
    render_type: String, // "preview" or "final"
    created_at: u64,
    size: u64,
    is_sequence: bool,
    frame_range: Option<String>, // e.g., "0001-0008"
    frame_count: Option<u32>,
    missing_frames: Option<String>, // e.g., "(0002-0004), 0007"
    /// Stable row key: a file's path; for a sequence its grouping key (folder, prefix, suffix, extension,
    /// software, render type) joined with '\0' — the name holds the frame range and changes while rendering
    #[serde(default)]
    id: String,
    /// Last modification, ms since the epoch (sequence: newest frame)
    #[serde(default)]
    modified: Option<u64>,
    /// Sequences: up to 16 frames spread evenly by frame number, for hover scrubbing
    #[serde(default)]
    preview_frames: Option<Vec<PreviewFrame>>,
}

/// One frame of a sequence; `name` is relative to the sequence folder (`OutputFile::path`)
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
struct PreviewFrame {
    name: String,
    frame: u32,
    /// ms since the epoch (0 if unknown)
    modified: u64,
}

/// Frames offered for scrubbing a sequence
const PREVIEW_FRAME_COUNT: usize = 16;
/// Missing ranges listed before the text ends with "…"
const MISSING_RANGES_SHOWN: usize = 10;

// Regex for frame number extraction - compiled once at first use
lazy_static! {
    // Pattern 1: name[._]0001.exr — separator required, non-greedy prefix
    static ref FRAME_SEP_REGEX: regex::Regex =
        regex::Regex::new(r"^(.*?)[\._](\d{3,})\.([a-zA-Z0-9]+)$").unwrap();
    // Pattern 2: 0001.exr — pure frame number, no name/separator
    static ref FRAME_ONLY_REGEX: regex::Regex =
        regex::Regex::new(r"^(\d{3,})\.([a-zA-Z0-9]+)$").unwrap();
    // Pattern 3: name0001.ext — digits directly attached, no separator
    static ref FRAME_NO_SEP_REGEX: regex::Regex =
        regex::Regex::new(r"^(.*[^0-9._])(\d{3,})\.([a-zA-Z0-9]+)$").unwrap();
    // Pattern 4: prefix0001_suffix.ext — frame number in the middle, followed by separator + text suffix
    // e.g. [OctaneExport]1091_Beauty.exr, render0001_Diffuse.exr
    static ref FRAME_MID_REGEX: regex::Regex =
        regex::Regex::new(r"^(.*?)(\d{3,})[._]([a-zA-Z][a-zA-Z0-9_]*)\.([a-zA-Z0-9]+)$").unwrap();
}

// Helper function to extract frame number from filename
// Returns (prefix, frame_number, suffix, extension)
// suffix is non-empty only for Pattern 4 (mid-name frame numbers like [OctaneExport]1091_Beauty.exr)
fn extract_frame_number(filename: &str) -> Option<(String, u32, String, String)> {
    // Match patterns like: name.001.exr, name_001.png
    // Requires 3+ digits to avoid grouping files like "1.png", "2.png"
    if let Some(caps) = FRAME_SEP_REGEX.captures(filename) {
        let prefix = caps.get(1).map_or("", |m| m.as_str()).to_string();
        let frame_num = caps.get(2)?.as_str().parse::<u32>().ok()?;
        let ext = caps.get(3)?.as_str().to_string();
        return Some((prefix, frame_num, String::new(), ext));
    }
    // Match pure frame number files: 001.exr, 0001.png
    if let Some(caps) = FRAME_ONLY_REGEX.captures(filename) {
        let frame_num = caps.get(1)?.as_str().parse::<u32>().ok()?;
        let ext = caps.get(2)?.as_str().to_string();
        return Some((String::new(), frame_num, String::new(), ext));
    }
    // Pattern 4: [OctaneExport]1091_Beauty.exr — frame number in the middle with suffix
    // Must be checked BEFORE Pattern 3 to correctly handle mid-name frame numbers
    if let Some(caps) = FRAME_MID_REGEX.captures(filename) {
        let prefix = caps.get(1).map_or("", |m| m.as_str()).to_string();
        let frame_num = caps.get(2)?.as_str().parse::<u32>().ok()?;
        let suffix = caps.get(3).map_or("", |m| m.as_str()).to_string();
        let ext = caps.get(4)?.as_str().to_string();
        return Some((prefix, frame_num, suffix, ext));
    }
    // Match no-separator pattern: untitled0185.jpg → prefix="untitled", frame=185
    if let Some(caps) = FRAME_NO_SEP_REGEX.captures(filename) {
        let prefix = caps.get(1).map_or("", |m| m.as_str()).to_string();
        let frame_num = caps.get(2)?.as_str().parse::<u32>().ok()?;
        let ext = caps.get(3)?.as_str().to_string();
        return Some((prefix, frame_num, String::new(), ext));
    }
    None
}

/// Missing frames of a sequence from its sorted, deduplicated frame numbers, in one pass:
/// "0003, (0005-0008)". Stops after `MISSING_RANGES_SHOWN` ranges with ", …" (a gap of millions of
/// frames is still one range; nothing is allocated per missing frame)
fn detect_missing_frames(sorted_unique: &[u32]) -> Option<String> {
    let mut text = String::new();
    let mut ranges = 0usize;
    for pair in sorted_unique.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b <= a.saturating_add(1) {
            continue;
        }
        if ranges == MISSING_RANGES_SHOWN {
            text.push_str(", …");
            break;
        }
        if ranges > 0 {
            text.push_str(", ");
        }
        let (start, end) = (a + 1, b - 1);
        if start == end {
            text.push_str(&format!("{:04}", start));
        } else {
            text.push_str(&format!("({:04}-{:04})", start, end));
        }
        ranges += 1;
    }
    if text.is_empty() { None } else { Some(text) }
}

/// Indices into `frames` (sorted, unique) of up to `PREVIEW_FRAME_COUNT` frames: targets
/// first + (last − first)·i/15, each taken as the nearest existing frame; all of them when there are fewer
fn pick_preview_frames(frames: &[u32]) -> Vec<usize> {
    let n = frames.len();
    if n <= PREVIEW_FRAME_COUNT {
        return (0..n).collect();
    }
    let first = frames[0] as u64;
    let last = frames[n - 1] as u64;
    let steps = (PREVIEW_FRAME_COUNT - 1) as u64;
    let mut picked: Vec<usize> = Vec::with_capacity(PREVIEW_FRAME_COUNT);
    for i in 0..PREVIEW_FRAME_COUNT as u64 {
        let target = first + (last - first) * i / steps;
        // First index with frame >= target, compared with the one before it (ties go to the lower frame)
        let upper = frames.partition_point(|&f| (f as u64) < target);
        let index = if upper == 0 {
            0
        } else if upper == n {
            n - 1
        } else if target - frames[upper - 1] as u64 <= frames[upper] as u64 - target {
            upper - 1
        } else {
            upper
        };
        // Targets only grow, so a repeat can only be the previous pick (sparse frames around a big gap)
        if picked.last() != Some(&index) {
            picked.push(index);
        }
    }
    picked
}

fn system_time_ms(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

// Helper function to check if file extension is an image format
fn is_image_format(ext: &str) -> bool {
    let image_formats = [
        "png", "jpg", "jpeg", "exr", "dpx", "tif", "tiff",
        "tga", "bmp", "hdr", "pic", "psd", "sgi", "rgb"
    ];
    image_formats.contains(&ext.to_lowercase().as_str())
}

/// Render Output lists only media (images, video, audio): project files, scripts and other files
/// that end up in render folders are skipped. The extension is the part after the last dot
fn is_output_media(name: &str) -> bool {
    const OTHER_MEDIA: &[&str] = &[
        // images beyond the sequence formats
        "webp", "gif", "psb", "avif", "cin", "jp2",
        // video
        "mp4", "mov", "m4v", "avi", "mkv", "webm", "mxf", "wmv", "flv", "mpg", "mpeg", "ogv",
        // audio
        "wav", "mp3", "aac", "flac", "ogg", "opus", "m4a", "aif", "aiff",
    ];
    let Some((_, ext)) = name.rsplit_once('.') else { return false };
    if ext.is_empty() {
        return false;
    }
    let ext = ext.to_ascii_lowercase();
    is_image_format(&ext) || OTHER_MEDIA.contains(&ext.as_str())
}

/// Groups numbered image files into sequences. Each name is parsed once; files with the same frame
/// number (shot.001.exr + shot_0001.exr) count as one frame
fn group_sequences(files: Vec<OutputFile>) -> Vec<OutputFile> {
    use std::collections::HashMap;

    /// (folder, prefix, suffix, extension, software, render type)
    type SeqKey = (String, String, String, String, String, String);

    let mut sequences: HashMap<SeqKey, Vec<(u32, OutputFile)>> = HashMap::new();
    let mut standalone_files = Vec::new();

    // Group by folder, prefix, suffix, extension, software and render type (Preview and Final stay apart)
    for file in files {
        match extract_frame_number(&file.name) {
            // Only image formats form sequences
            Some((prefix, frame, suffix, ext)) if is_image_format(&ext) => {
                let parent_dir = std::path::Path::new(&file.path)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                let key = (parent_dir, prefix, suffix, ext, file.software.clone(), file.render_type.clone());
                sequences.entry(key).or_default().push((frame, file));
            }
            _ => standalone_files.push(file),
        }
    }

    let mut result = Vec::new();

    for (key, mut seq_files) in sequences {
        // Stable: among files with the same number the scan order decides which comes first
        seq_files.sort_by_key(|(frame, _)| *frame);

        // One entry per frame number; the newest file stands for a duplicated number
        let mut frames: Vec<u32> = Vec::with_capacity(seq_files.len());
        let mut frame_files: Vec<usize> = Vec::with_capacity(seq_files.len());
        for (index, (frame, file)) in seq_files.iter().enumerate() {
            if frames.last() == Some(frame) {
                if let Some(slot) = frame_files.last_mut() {
                    if file.modified > seq_files[*slot].1.modified {
                        *slot = index;
                    }
                }
            } else {
                frames.push(*frame);
                frame_files.push(index);
            }
        }

        // A single frame number (even held by several files) is not a sequence
        if frames.len() < 2 {
            standalone_files.extend(seq_files.into_iter().map(|(_, file)| file));
            continue;
        }

        let (dir_path, prefix, suffix, ext, software, render_type) = key;
        let first_frame = frames[0];
        let last_frame = frames[frames.len() - 1];

        // Display name: prefix + frame range + suffix + ext. A prefix of only digits ("0" from "0002.exr") is dropped
        let use_prefix = !prefix.is_empty() && !prefix.chars().all(|c| c.is_ascii_digit());
        let has_suffix = !suffix.is_empty();
        let display_name = match (use_prefix, has_suffix) {
            (true, true) => format!("{}.{:04}-{:04}_{}.{}", &prefix, first_frame, last_frame, &suffix, &ext),
            (true, false) => format!("{}.{:04}-{:04}.{}", &prefix, first_frame, last_frame, &ext),
            (false, true) => format!("{:04}-{:04}_{}.{}", first_frame, last_frame, &suffix, &ext),
            (false, false) => format!("{:04}-{:04}.{}", first_frame, last_frame, &ext),
        };

        // Every file is on disk, duplicates included
        let total_size: u64 = seq_files.iter().map(|(_, f)| f.size).sum();
        let modified = seq_files.iter().filter_map(|(_, f)| f.modified).max();
        let preview_frames: Vec<PreviewFrame> = pick_preview_frames(&frames)
            .into_iter()
            .map(|i| {
                let file = &seq_files[frame_files[i]].1;
                PreviewFrame { name: file.name.clone(), frame: frames[i], modified: file.modified.unwrap_or(0) }
            })
            .collect();
        let id = [dir_path.as_str(), &prefix, &suffix, &ext, &software, &render_type].join("\0");
        let created_at = seq_files[0].1.created_at;

        result.push(OutputFile {
            name: display_name,
            path: dir_path,
            software,
            render_type,
            created_at,
            size: total_size,
            is_sequence: true,
            frame_range: Some(format!("{:04}-{:04}", first_frame, last_frame)),
            frame_count: Some(frames.len() as u32),
            missing_frames: detect_missing_frames(&frames),
            id,
            modified,
            preview_frames: Some(preview_frames),
        });
    }

    for file in standalone_files {
        result.push(OutputFile {
            id: file.path.clone(),
            is_sequence: false,
            frame_range: None,
            frame_count: None,
            missing_frames: None,
            preview_frames: None,
            ..file
        });
    }

    result
}

// Helper function to recursively scan directory for output files
fn scan_output_dir_recursive(
    dir: &PathBuf,
    software: &str,
    render_type: &str,
    outputs: &mut Vec<OutputFile>,
    depth: usize,
    scene_filter: &Option<String>,
    shot_filter: &Option<String>
) {
    // Prevent infinite recursion with depth limit
    if depth > 10 {
        return;
    }

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(metadata) = entry.metadata() {
                let path = entry.path();

                // Recursively scan all subdirectories (no filtering at directory level)
                if metadata.is_dir() {
                    scan_output_dir_recursive(&path, software, render_type, outputs, depth + 1, scene_filter, shot_filter);
                } else if metadata.is_file() {
                    let file_name = entry.file_name().to_string_lossy().to_string();

                    // Skip hidden files and system files
                    if file_name.starts_with('.') || file_name.starts_with('~') {
                        continue;
                    }

                    // Only media: no .aep / .jsx / .blend / sidecar files in the list
                    if !is_output_media(&file_name) {
                        continue;
                    }

                    // Filter by checking if file is inside the correct folder structure
                    let should_include = {
                        // Get parent directory path (without filename)
                        let dir_path = if let Some(parent) = path.parent() {
                            parent.to_string_lossy().to_string()
                        } else {
                            String::new()
                        };

                        // Split path into components (folders)
                        let path_components: Vec<&str> = dir_path
                            .split(['/', '\\'])
                            .filter(|s| !s.is_empty())
                            .collect();

                        let mut matches = true;

                        // If both scene and shot filters are present, check they appear in correct order
                        if scene_filter.is_some() && shot_filter.is_some() {
                            if let (Some(ref scene), Some(ref shot)) = (scene_filter, shot_filter) {
                                let scene_normalized = file_naming::sanitize_folder_name(scene);
                                let shot_normalized = file_naming::sanitize_folder_name(shot);

                                // Find indices of scene and shot folders
                                let scene_index = path_components.iter().position(|&component| {
                                    let comp_normalized = file_naming::sanitize_folder_name(component);
                                    comp_normalized == scene_normalized
                                });

                                let shot_index = path_components.iter().position(|&component| {
                                    let comp_normalized = file_naming::sanitize_folder_name(component);
                                    // Match exact folder name (e.g., "001")
                                    comp_normalized == shot_normalized
                                });

                                // Both must exist AND shot must come after scene in the path
                                matches = match (scene_index, shot_index) {
                                    (Some(sc_idx), Some(sh_idx)) => sh_idx > sc_idx,
                                    _ => false
                                };
                            }
                        } else {
                            // Only one filter present, check individually

                            // Check scene filter if present
                            if let Some(ref scene) = scene_filter {
                                let scene_normalized = file_naming::sanitize_folder_name(scene);

                                let has_scene_folder = path_components.iter().any(|&component| {
                                    let comp_normalized = file_naming::sanitize_folder_name(component);
                                    comp_normalized == scene_normalized
                                });

                                if !has_scene_folder {
                                    matches = false;
                                }
                            }

                            // Check shot filter if present
                            if matches && shot_filter.is_some() {
                                if let Some(ref shot) = shot_filter {
                                    let shot_normalized = file_naming::sanitize_folder_name(shot);

                                    let has_shot_folder = path_components.iter().any(|&component| {
                                        let comp_normalized = file_naming::sanitize_folder_name(component);
                                        // Match exact folder name (e.g., "001")
                                        comp_normalized == shot_normalized
                                    });

                                    if !has_shot_folder {
                                        matches = false;
                                    }
                                }
                            }
                        }

                        matches
                    };

                    if should_include {

                        if let Ok(created) = metadata.created().or_else(|_| metadata.modified()) {
                            if let Ok(duration) = created.duration_since(std::time::UNIX_EPOCH) {
                                outputs.push(OutputFile {
                                    name: file_name,
                                    path: path.to_string_lossy().to_string(),
                                    software: software.to_lowercase().replace("aftereffects", "after-effects"),
                                    render_type: render_type.to_string(),
                                    created_at: duration.as_secs(),
                                    size: metadata.len(),
                                    is_sequence: false,
                                    frame_range: None,
                                    frame_count: None,
                                    missing_frames: None,
                                    id: path.to_string_lossy().to_string(),
                                    modified: metadata.modified().ok().and_then(system_time_ms),
                                    preview_frames: None,
                                });
                            }
                        }
                    }
                }
            }
        }
    }
}

#[tauri::command]
async fn get_project_outputs(
    project_path: String,
    scene_filter: Option<String>,
    shot_filter: Option<String>,
    special_context: Option<String>
) -> Result<Vec<OutputFile>, String> {
    #[cfg(debug_assertions)]
    let t = std::time::Instant::now();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<OutputFile>, String> {
    let project_dir = PathBuf::from(&project_path);
    let mut outputs = Vec::new();

    // Read project metadata to check has_scenes
    let project = read_project_metadata(&project_dir)?;
    let has_scenes = project.has_scenes.unwrap_or(false);

    // Define software folders to scan
    let software_folders = SOFTWARE_FOLDERS;

    for software in &software_folders {
        let software_dir = project_dir.join(software);
        if !software_dir.exists() {
            continue;
        }

        // Determine render folder name (Render for most, Output for AfterEffects and DaVinci in projects without shots)
        let render_folder = if matches!(*software, "AfterEffects" | "DaVinci") { "Output" } else { "Render" };

        if has_scenes {
            // New hierarchy: Software/SCENE_CODE/Render/Preview/
            // Sanitize scene filter to match folder naming convention
            let sanitized_scene_filter = scene_filter.as_ref().map(|f| file_naming::sanitize_folder_name(f));

            // Scan all scene folders
            if let Ok(entries) = fs::read_dir(&software_dir) {
                for entry in entries.flatten() {
                    let entry_path = entry.path();
                    if entry_path.is_dir() {
                        let scene_name = entry.file_name().to_string_lossy().to_string();

                        // Skip hidden folders and special folders
                        if scene_name.starts_with('.') || scene_name.starts_with('_') {
                            continue;
                        }

                        // Apply scene filter (compare sanitized names)
                        if let Some(ref filter) = sanitized_scene_filter {
                            if file_naming::sanitize_folder_name(&scene_name) != *filter {
                                continue;
                            }
                        }

                        // Check Render/Preview inside scene folder
                        let preview_dir = entry_path.join(render_folder).join("Preview");
                        if preview_dir.exists() {
                            scan_output_dir_recursive(&preview_dir, software, "preview", &mut outputs, 0, &None, &shot_filter);
                        }

                        // Check Render/Final inside scene folder
                        let final_dir = entry_path.join(render_folder).join("Final");
                        if final_dir.exists() {
                            scan_output_dir_recursive(&final_dir, software, "final", &mut outputs, 0, &None, &shot_filter);
                        }
                    }
                }
            }
        } else {
            // Flat hierarchy: Software/Render/Preview/
            let preview_dir = software_dir.join(render_folder).join("Preview");
            if preview_dir.exists() {
                scan_output_dir_recursive(&preview_dir, software, "preview", &mut outputs, 0, &scene_filter, &shot_filter);
            }

            let final_dir = software_dir.join(render_folder).join("Final");
            if final_dir.exists() {
                scan_output_dir_recursive(&final_dir, software, "final", &mut outputs, 0, &scene_filter, &shot_filter);
            }
        }
    }

    // Scan _GlobalCompose scene folders — only in compose special context
    let is_compose_context = special_context.as_deref() == Some("compose");
    let global_compose_dir = project_dir.join("_GlobalCompose");
    if !is_compose_context { return Ok(group_sequences(outputs)); }
    // Label compose outputs with the project's compose software (folder-style name, like other software labels)
    let compose_label = match project.compose_software.as_ref().and_then(|keys| keys.first()) {
        Some(key) => get_software_folder_name(key).to_string(),
        None => return Ok(group_sequences(outputs)),
    };
    if global_compose_dir.exists() {
        // Whole-project compose renders: _GlobalCompose/Output (DaVinci Resolve's render folder)
        for (sub, kind) in [("Preview", "preview"), ("Final", "final")] {
            let dir = global_compose_dir.join("Output").join(sub);
            if dir.exists() {
                scan_output_dir_recursive(&dir, &compose_label, kind, &mut outputs, 0, &None, &None);
            }
        }

        if let Ok(entries) = fs::read_dir(&global_compose_dir) {
            for entry in entries.flatten() {
                let entry_path = entry.path();
                if !entry_path.is_dir() { continue; }

                let scene_name = entry.file_name().to_string_lossy().to_string();
                if scene_name.starts_with('.') || scene_name.starts_with('_') { continue; }

                let preview_dir = entry_path.join("Output").join("Preview");
                if preview_dir.exists() {
                    scan_output_dir_recursive(&preview_dir, &compose_label, "preview", &mut outputs, 0, &None, &None);
                }

                let final_dir = entry_path.join("Output").join("Final");
                if final_dir.exists() {
                    scan_output_dir_recursive(&final_dir, &compose_label, "final", &mut outputs, 0, &None, &None);
                }
            }
        }
    }

    // Group image sequences
    let grouped_outputs = group_sequences(outputs);

    Ok(grouped_outputs)
    })
    .await
    .map_err(|e| e.to_string())?;
    #[cfg(debug_assertions)]
    println!("[PERF] get_project_outputs: {}ms", t.elapsed().as_millis());
    result
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSceneFoldersInput {
    project_path: String,
    scene_code: String, // e.g., "RUNB", "INTRO" (no SC_ prefix)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateShotFoldersInput {
    project_path: String,
    scene_code: String, // e.g., "RUNB", "INTRO" (no SC_ prefix)
    shot_code: String,  // e.g., "001", "010" (no SH prefix, just 3-digit number)
}

/// Mirrors validateSceneName in src/utils/fileNaming.ts (defense for any other caller): an empty name would
/// put scene folders straight into the software folder root, and folders starting with "_" are skipped by the
/// version/output scanners ("_PROJECT" would also land in UnrealEngine/_Project on Windows)
fn validate_scene_folder_name(folder_name: &str) -> Result<(), String> {
    if folder_name.is_empty() {
        return Err("Scene name needs at least one Latin letter or digit".to_string());
    }
    if folder_name.starts_with('_') {
        return Err("Scene name can't start with \"_\"".to_string());
    }
    Ok(())
}

#[tauri::command]
fn create_scene_folders(input: CreateSceneFoldersInput) -> Result<(), String> {
    let project_path = PathBuf::from(&input.project_path);

    // Read project metadata to get software list
    let project = read_project_metadata(&project_path)?;

    let scene_folder_name = file_naming::sanitize_folder_name(&input.scene_code);
    validate_scene_folder_name(&scene_folder_name)?;

    // Create scene folder inside each software folder with full hierarchy
    for software in &project.software {
        let software_folder_name = get_software_folder_name(&software.name);
        let software_path = project_path.join(&software_folder_name);

        // Create software directory if it doesn't exist
        if !software_path.exists() {
            fs::create_dir_all(&software_path)
                .map_err(|e| format!("Failed to create software folder {}: {}", software_path.display(), e))?;
        }

        // Create scene folder inside software folder: Software/SCENE_CODE/
        let scene_path = software_path.join(&scene_folder_name);

        // Get full folder template for this software and create inside scene folder
        let software_folders = get_folder_template(&software.name, true, project.has_shots.unwrap_or(false));
        for folder_item in software_folders {
            create_folder_item(&scene_path, &folder_item)?;
        }
    }

    // Create scene folder in _GlobalCompose — only if Compose is enabled for this project
    if project.compose_software.as_ref().map_or(false, |v| !v.is_empty()) {
        let global_compose_scene = project_path.join("_GlobalCompose").join(&scene_folder_name);
        fs::create_dir_all(&global_compose_scene)
            .map_err(|e| format!("Failed to create scene folder in _GlobalCompose: {}", e))?;
    }

    Ok(())
}

#[tauri::command]
fn create_shot_folders(input: CreateShotFoldersInput) -> Result<(), String> {
    let project_path = PathBuf::from(&input.project_path);

    // Read project metadata to get software list
    let project = read_project_metadata(&project_path)?;

    let scene_folder_name = if !input.scene_code.is_empty() {
        file_naming::sanitize_folder_name(&input.scene_code)
    } else {
        String::new()
    };
    let shot_folder_name = file_naming::sanitize_folder_name(&input.shot_code);

    // Render/Output subfolders for shots
    let render_subfolders = vec!["Preview", "Final", "Passes"];
    let output_subfolders = vec!["Preview", "Final"];

    for software in &project.software {
        let software_folder_name = get_software_folder_name(&software.name);
        let software_path = project_path.join(&software_folder_name);

        // Determine if this software uses Render or Output folder
        let (render_folder, subfolders): (&str, &Vec<&str>) = match software.name.to_lowercase().as_str() {
            "after-effects" | "after effects" => ("Output", &output_subfolders),
            _ => ("Render", &render_subfolders),
        };

        for subfolder in subfolders {
            // New hierarchy: Software/SCENE_CODE/Render/Preview/SHOT_CODE/
            // Or for shots-only: Software/Render/Preview/SHOT_CODE/
            let shot_folder = if scene_folder_name.is_empty() {
                software_path.join(render_folder).join(subfolder).join(&shot_folder_name)
            } else {
                software_path.join(&scene_folder_name).join(render_folder).join(subfolder).join(&shot_folder_name)
            };
            fs::create_dir_all(&shot_folder)
                .map_err(|e| format!("Failed to create shot folder {}: {}", shot_folder.display(), e))?;
        }
    }

    Ok(())
}

#[tauri::command]
fn create_global_compose_shot_folders(
    project_path: String,
    scene_code: String,
    shot_code: String,
) -> Result<(), String> {
    let base = PathBuf::from(&project_path)
        .join("_GlobalCompose")
        .join(file_naming::sanitize_folder_name(&scene_code))
        .join("Output");
    fs::create_dir_all(base.join("Preview").join(file_naming::sanitize_folder_name(&shot_code)))
        .map_err(|e| format!("Failed to create Preview folder: {}", e))?;
    fs::create_dir_all(base.join("Final").join(file_naming::sanitize_folder_name(&shot_code)))
        .map_err(|e| format!("Failed to create Final folder: {}", e))?;
    Ok(())
}


/// Called when Compose-only software (DaVinci Resolve) is chosen in Compose: its media folder and the
/// whole-project compose render folders. Also makes sure _GlobalCompose exists before the watcher restarts,
/// so saved versions show up live
#[tauri::command]
fn setup_compose_only_software(project_path: String, software: String) -> Result<(), String> {
    setup_compose_only_folders(Path::new(&project_path), &software).map(|_| ())
}

#[tauri::command]
fn rename_scene_folders(
    project_path: String,
    old_folder_name: String,
    new_folder_name: String,
) -> Result<u32, String> {
    let project_path_buf = PathBuf::from(&project_path);
    let mut renamed_count = 0;

    // Read project metadata to get software list
    let project = read_project_metadata(&project_path_buf)?;

    let old_name = file_naming::sanitize_folder_name(&old_folder_name);
    let new_name = file_naming::sanitize_folder_name(&new_folder_name);
    validate_scene_folder_name(&new_name)?;

    // New hierarchy: scene folders are at Software/SCENE_CODE/ level
    for software in &project.software {
        let software_folder_name = get_software_folder_name(&software.name);
        let software_path = project_path_buf.join(&software_folder_name);

        if software_path.exists() {
            let old_scene_folder = software_path.join(&old_name);
            let new_scene_folder = software_path.join(&new_name);

            // Only rename if old folder exists and new folder doesn't exist
            if old_scene_folder.exists() {
                if new_scene_folder.exists() {
                    return Err(format!(
                        "Cannot rename: destination folder already exists: {}",
                        new_scene_folder.display()
                    ));
                }

                fs::rename(&old_scene_folder, &new_scene_folder)
                    .map_err(|e| {
                        format!(
                            "Failed to rename folder from {} to {}: {}",
                            old_scene_folder.display(),
                            new_scene_folder.display(),
                            e
                        )
                    })?;

                renamed_count += 1;
            }
        }
    }

    // Also rename scene folder in _GlobalCompose
    let global_compose_path = project_path_buf.join("_GlobalCompose");
    if global_compose_path.exists() {
        let old_compose_scene = global_compose_path.join(&old_name);
        let new_compose_scene = global_compose_path.join(&new_name);

        if old_compose_scene.exists() && !new_compose_scene.exists() {
            fs::rename(&old_compose_scene, &new_compose_scene)
                .map_err(|e| {
                    format!(
                        "Failed to rename _GlobalCompose scene folder: {}",
                        e
                    )
                })?;
            renamed_count += 1;
        }
    }

    Ok(renamed_count)
}

#[tauri::command]
fn rename_shot_folders(
    project_path: String,
    scene_folder_name: String,
    old_shot_folder_name: String,
    new_shot_folder_name: String,
) -> Result<u32, String> {
    let project_path = PathBuf::from(&project_path);
    let mut renamed_count = 0;

    // List of software and their render/output folders
    let software_configs = SOFTWARE_RENDER_FOLDERS;

    for (software, folders) in software_configs {
        let software_path = project_path.join(software);
        if software_path.exists() {
            for folder in folders {
                let render_folder_path = if scene_folder_name.is_empty() {
                    software_path.join(folder)
                } else {
                    software_path.join(&scene_folder_name).join(folder)
                };
                let old_shot_folder = render_folder_path.join(&old_shot_folder_name);
                let new_shot_folder = render_folder_path.join(&new_shot_folder_name);

                // Only rename if old folder exists and new folder doesn't exist
                if old_shot_folder.exists() {
                    if new_shot_folder.exists() {
                        return Err(format!(
                            "Cannot rename: destination folder already exists: {}",
                            new_shot_folder.display()
                        ));
                    }

                    fs::rename(&old_shot_folder, &new_shot_folder)
                        .map_err(|e| {
                            format!(
                                "Failed to rename shot folder from {} to {}: {}",
                                old_shot_folder.display(),
                                new_shot_folder.display(),
                                e
                            )
                        })?;

                    renamed_count += 1;
                }
            }
        }
    }

    // Also rename shot folders inside _GlobalCompose
    if !scene_folder_name.is_empty() {
        let global_compose_dir = project_path.join("_GlobalCompose").join(&scene_folder_name);
        if global_compose_dir.exists() {
            for folder in &["Output/Preview", "Output/Final"] {
                let render_path = global_compose_dir.join(folder);
                let old_f = render_path.join(&old_shot_folder_name);
                let new_f = render_path.join(&new_shot_folder_name);
                if old_f.exists() {
                    if new_f.exists() {
                        return Err(format!(
                            "Cannot rename: destination folder already exists: {}",
                            new_f.display()
                        ));
                    }
                    fs::rename(&old_f, &new_f)
                        .map_err(|e| format!("Failed to rename GlobalCompose shot folder: {}", e))?;
                    renamed_count += 1;
                }
            }
        }
    }

    Ok(renamed_count)
}

// Window state management structures
#[derive(Debug, Serialize, Deserialize)]
struct MonitorInfo {
    index: usize,
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    is_primary: bool,
}

// Internal function for getting monitors (used by both command and startup)
#[cfg(target_os = "windows")]
fn get_monitors_internal() -> Result<Vec<MonitorInfo>, String> {
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HMONITOR, HDC, MONITORINFOEXW,
    };
    use windows::Win32::Foundation::{BOOL, LPARAM, RECT};

    unsafe extern "system" fn monitor_enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let monitors = &mut *(lparam.0 as *mut Vec<MonitorInfo>);

        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;

        if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _ as *mut _).as_bool() {
            let rect = info.monitorInfo.rcMonitor;
            let device_name = String::from_utf16_lossy(
                &info.szDevice.iter()
                    .take_while(|&&c| c != 0)
                    .map(|&c| c)
                    .collect::<Vec<u16>>()
            );

            let is_primary = info.monitorInfo.dwFlags & 1 == 1; // MONITORINFOF_PRIMARY

            monitors.push(MonitorInfo {
                index: monitors.len(),
                name: device_name,
                x: rect.left,
                y: rect.top,
                width: (rect.right - rect.left) as u32,
                height: (rect.bottom - rect.top) as u32,
                is_primary,
            });
        }

        BOOL::from(true)
    }

    let mut monitors = Vec::new();

    unsafe {
        EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(monitor_enum_proc),
            LPARAM(&mut monitors as *mut _ as isize),
        );
    }

    // Primary first, then left-to-right, top-to-bottom — stable across sessions
    monitors.sort_by(|a: &MonitorInfo, b: &MonitorInfo| {
        b.is_primary.cmp(&a.is_primary)
            .then(a.x.cmp(&b.x))
            .then(a.y.cmp(&b.y))
    });
    for (i, m) in monitors.iter_mut().enumerate() {
        m.index = i;
    }
    Ok(monitors)
}

#[cfg(not(target_os = "windows"))]
fn get_monitors_internal() -> Result<Vec<MonitorInfo>, String> {
    Ok(vec![MonitorInfo {
        index: 0,
        name: "Primary Monitor".to_string(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        is_primary: true,
    }])
}

#[tauri::command]
fn get_available_monitors() -> Result<Vec<MonitorInfo>, String> {
    get_monitors_internal()
}

#[tauri::command]
fn set_window_to_monitor(
    window: tauri::Window,
    monitor_index: usize,
) -> Result<(), String> {
    let monitors = get_available_monitors()?;

    let monitor = monitors.get(monitor_index)
        .ok_or_else(|| format!("Monitor index {} not found", monitor_index))?;

    // Move window to monitor's position
    window.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
        x: monitor.x,
        y: monitor.y,
    })).map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
fn is_position_valid(x: i32, y: i32) -> Result<bool, String> {
    let monitors = get_available_monitors()?;

    // Check if position is within any monitor bounds (with some tolerance)
    // We check if the point is within 100px of any monitor bounds to allow
    // for windows that might be partially off-screen
    for monitor in monitors {
        let tolerance = 100;
        let in_bounds = x >= monitor.x - tolerance
            && x < monitor.x + monitor.width as i32 + tolerance
            && y >= monitor.y - tolerance
            && y < monitor.y + monitor.height as i32 + tolerance;

        if in_bounds {
            return Ok(true);
        }
    }

    Ok(false)
}

#[tauri::command]
fn reset_window_position(window: tauri::Window) -> Result<(), String> {
    // Center window on primary monitor
    let monitors = get_available_monitors()?;
    let primary = monitors.iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .ok_or_else(|| "No monitors found".to_string())?;

    let window_width = 1920;
    let window_height = 900;

    let center_x = primary.x + (primary.width as i32 - window_width) / 2;
    let center_y = primary.y + (primary.height as i32 - window_height) / 2;

    window.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
        x: center_x,
        y: center_y,
    })).map_err(|e| e.to_string())?;

    window.set_size(tauri::Size::Physical(tauri::PhysicalSize {
        width: window_width as u32,
        height: window_height as u32,
    })).map_err(|e| e.to_string())?;

    Ok(())
}

// ============================================
// Category Folder Management Commands
// ============================================

#[tauri::command]
async fn ensure_category_folder(
    projects_dir: String,
    category_name: String
) -> Result<String, String> {
    let category_path = PathBuf::from(&projects_dir).join(&category_name);

    if !category_path.exists() {
        fs::create_dir_all(&category_path)
            .map_err(|e| format!("Failed to create category folder: {}", e))?;
    }

    Ok(category_path.to_string_lossy().to_string())
}

#[tauri::command]
async fn rename_category_folder(
    projects_dir: String,
    old_name: String,
    new_name: String
) -> Result<(), String> {
    let old_path = PathBuf::from(&projects_dir).join(&old_name);
    let new_path = PathBuf::from(&projects_dir).join(&new_name);

    if old_path.exists() {
        // The open project may be inside: its watcher is released for the rename
        tauri::async_runtime::spawn_blocking(move || {
            with_watcher_released(&[old_path.clone()], || fs::rename(&old_path, &new_path))
        })
        .await
        .map_err(|e| format!("Failed to rename category folder: {}", e))?
        .map_err(|e| format!("Failed to rename category folder: {}", e))?;
    }

    Ok(())
}

#[derive(Serialize)]
struct ProjectScan {
    projects: Vec<Project>,
    /// Project folders whose .project-metadata.json exists but couldn't be read or parsed
    unreadable: Vec<String>,
}

#[tauri::command]
async fn scan_projects_in_folder(folder_path: String, category_name: Option<String>) -> Result<ProjectScan, String> {
    let path = PathBuf::from(&folder_path);
    let mut scan = ProjectScan { projects: Vec::new(), unreadable: Vec::new() };

    if !path.exists() {
        return Ok(scan);
    }

    if let Ok(entries) = fs::read_dir(&path) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let metadata_path = entry.path().join(".project-metadata.json");
                if metadata_path.exists() {
                    let actual_path = entry.path().to_string_lossy().to_string();
                    let parsed = fs::read_to_string(&metadata_path)
                        .map_err(|e| e.to_string())
                        .and_then(|content| serde_json::from_str::<Project>(&content).map_err(|e| e.to_string()));
                    let mut project = match parsed {
                        Ok(project) => project,
                        Err(e) => {
                            // Reported to the UI instead of silently hiding the project
                            println!("[Scan] Unreadable project metadata in {}: {}", actual_path, e);
                            scan.unreadable.push(actual_path);
                            continue;
                        }
                    };

                    // Check if path changed (project was moved manually)
                    let path_changed = project.path != actual_path;

                    // Update path from actual folder location
                    project.path = actual_path;

                    // Set category from folder name, not from metadata
                    project.category = category_name.clone();

                    // Save updated metadata if path changed
                    if path_changed {
                        if let Ok(json) = serde_json::to_string_pretty(&project) {
                            let _ = fs::write(&metadata_path, json);
                        }
                    }

                    scan.projects.push(project);
                }
            }
        }
    }

    Ok(scan)
}

#[tauri::command]
async fn move_projects_to_category(
    projects_dir: String,
    from_category: String,
    to_category: String
) -> Result<(), String> {
    let from_path = PathBuf::from(&projects_dir).join(&from_category);
    let to_path = PathBuf::from(&projects_dir).join(&to_category);

    // Ensure target folder exists
    fs::create_dir_all(&to_path)
        .map_err(|e| format!("Failed to create target folder: {}", e))?;

    // Move all subfolders (projects) - category is determined by folder, not metadata.
    // The open project may be among them: its watcher is released for the moves
    if from_path.exists() {
        tauri::async_runtime::spawn_blocking(move || {
            with_watcher_released(&[from_path.clone()], || -> Result<(), String> {
                if let Ok(entries) = fs::read_dir(&from_path) {
                    for entry in entries.flatten() {
                        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                            let dest = to_path.join(entry.file_name());
                            fs::rename(entry.path(), &dest)
                                .map_err(|e| format!("Failed to move project: {}", e))?;
                        }
                    }
                }
                Ok(())
            })
        })
        .await
        .map_err(|e| format!("Failed to move projects: {}", e))??;
    }

    Ok(())
}

#[tauri::command]
async fn remove_empty_folder(folder_path: String) -> Result<(), String> {
    let path = PathBuf::from(&folder_path);
    if path.exists() && path.is_dir() {
        // Only remove if folder is empty
        let is_empty = fs::read_dir(&path)
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(false);

        if is_empty {
            fs::remove_dir(&path)
                .map_err(|e| format!("Failed to remove folder: {}", e))?;
        }
    }
    Ok(())
}

// Read window startup config from JSON file
fn read_window_config(app_handle: &tauri::AppHandle) -> WindowStartupConfig {
    let config_path = app_handle.path_resolver()
        .app_data_dir()
        .map(|p| p.join("window-config.json"));

    config_path
        .and_then(|p| std::fs::read_to_string(&p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

// Apply window settings before showing the window
fn apply_window_startup_settings(window: &tauri::Window, app_handle: &tauri::AppHandle) {
    let config = read_window_config(app_handle);

    if config.auto_maximize_on_launch {
        // Move to preferred monitor and maximize
        if let Ok(monitors) = get_monitors_internal() {
            if let Some(monitor) = monitors.get(config.preferred_monitor) {
                let _ = window.set_position(tauri::Position::Physical(
                    tauri::PhysicalPosition { x: monitor.x, y: monitor.y }
                ));
                let _ = window.maximize();
                return;
            }
        }
    }

    // Restore saved position if auto-maximize is off
    let cx = config.x;
    let cy = config.y;
    let cw = config.width;
    let ch = config.height;

    let pos_valid  = cx.map_or(false, |x| x > -10000) && cy.map_or(false, |y| y > -10000);
    let size_valid = cw.map_or(false, |w| w >= 300) && ch.map_or(false, |h| h >= 200);
    let has_state  = cx.is_some() || cy.is_some() || cw.is_some() || ch.is_some();

    if pos_valid && size_valid {
        let _ = window.set_position(tauri::Position::Physical(
            tauri::PhysicalPosition { x: cx.unwrap(), y: cy.unwrap() }
        ));
        let _ = window.set_size(tauri::Size::Physical(
            tauri::PhysicalSize { width: cw.unwrap(), height: ch.unwrap() }
        ));
    } else if has_state {
        // Corrupt state (e.g. saved while minimized) — center at default size
        if let Ok(Some(monitor)) = window.primary_monitor() {
            let ms = monitor.size();
            let mp = monitor.position();
            let dw = 1920u32;
            let dh = 900u32;
            let dx = (mp.x + ((ms.width as i32 - dw as i32) / 2)).max(mp.x);
            let dy = (mp.y + ((ms.height as i32 - dh as i32) / 2)).max(mp.y);
            let _ = window.set_position(tauri::Position::Physical(
                tauri::PhysicalPosition { x: dx, y: dy }
            ));
            let _ = window.set_size(tauri::Size::Physical(
                tauri::PhysicalSize { width: dw, height: dh }
            ));
        }
    }
    // else: fresh install (all None) — Tauri uses tauri.conf.json defaults

    if config.is_maximized == Some(true) {
        let _ = window.maximize();
    }
}

#[tauri::command]
fn save_window_config(app_handle: tauri::AppHandle, config: WindowStartupConfig) -> Result<(), String> {
    let config_path = app_handle.path_resolver()
        .app_data_dir()
        .ok_or("Failed to get app data dir")?
        .join("window-config.json");

    // Ensure directory exists
    if let Some(parent) = config_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let json = serde_json::to_string_pretty(&config)
        .map_err(|e| e.to_string())?;
    std::fs::write(&config_path, json)
        .map_err(|e| e.to_string())?;
    Ok(())
}

// ── Project backup commands ──────────────────────────────────────────────────

#[tauri::command]
fn backup_project_json(
    project_id: String,
    json_data: String,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let backup_dir = app_handle
        .path_resolver()
        .app_data_dir()
        .ok_or("Failed to get app data dir")?
        .join("project-backups");

    fs::create_dir_all(&backup_dir)
        .map_err(|e| format!("Failed to create backup directory: {}", e))?;

    let backup_path = backup_dir.join(format!("{}.json", project_id));
    fs::write(&backup_path, &json_data)
        .map_err(|e| format!("Failed to write backup: {}", e))?;

    Ok(())
}

#[tauri::command]
fn get_archived_backups(app_handle: tauri::AppHandle) -> Result<Vec<serde_json::Value>, String> {
    let backup_dir = app_handle
        .path_resolver()
        .app_data_dir()
        .ok_or("Failed to get app data dir")?
        .join("project-backups");

    if !backup_dir.exists() {
        return Ok(vec![]);
    }

    let mut backups = Vec::new();
    let entries = fs::read_dir(&backup_dir)
        .map_err(|e| format!("Failed to read backup directory: {}", e))?;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) {
                    backups.push(value);
                }
            }
        }
    }

    Ok(backups)
}

/// Move archived-project backups of a renamed or removed category: `category` and the category part of `path`.
/// Without this, backups of the old category disappear from Finance and would reappear in a new
/// category with the old name. Returns how many backups were changed
fn move_backups_category_in(backup_dir: &Path, projects_dir: &str, old_category: &str, new_category: &str) -> Result<u32, String> {
    if !backup_dir.exists() {
        return Ok(0);
    }
    let old_prefix = format!("{}\\{}\\", projects_dir.trim_end_matches(['\\', '/']), old_category).to_lowercase();
    let new_prefix = format!("{}\\{}\\", projects_dir.trim_end_matches(['\\', '/']), new_category);

    let mut moved = 0u32;
    let entries = fs::read_dir(backup_dir).map_err(|e| format!("Failed to read backup directory: {}", e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else { continue };
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&content) else { continue };
        if value.get("category").and_then(|c| c.as_str()) != Some(old_category) {
            continue;
        }
        value["category"] = serde_json::Value::String(new_category.to_string());
        if let Some(project_path) = value.get("path").and_then(|p| p.as_str()) {
            // Windows paths: compare the prefix case-insensitively, keep the rest as is
            // Split by characters of the original string: lowercasing can change byte lengths
            let split = project_path.char_indices().nth(old_prefix.chars().count()).map(|(i, _)| i);
            if let Some(split) = split {
                if project_path[..split].to_lowercase() == old_prefix {
                    let rest = &project_path[split..];
                    value["path"] = serde_json::Value::String(format!("{}{}", new_prefix, rest));
                }
            }
        }
        let json = serde_json::to_string(&value).map_err(|e| format!("Failed to serialize backup: {}", e))?;
        fs::write(&path, json).map_err(|e| format!("Failed to write backup: {}", e))?;
        moved += 1;
    }
    Ok(moved)
}

#[cfg(test)]
mod software_folder_tests {
    use super::*;

    #[test]
    fn folder_lists_are_consistent() {
        let all: std::collections::HashSet<_> = SOFTWARE_FOLDERS.iter().collect();
        assert_eq!(all.len(), SOFTWARE_FOLDERS.len(), "duplicate in SOFTWARE_FOLDERS");
        // Scene folders = every software folder except DaVinci's shared media folder
        assert!(!SCENE_SOFTWARE_FOLDERS.contains(&"DaVinci"));
        assert_eq!(SCENE_SOFTWARE_FOLDERS.len() + 1, SOFTWARE_FOLDERS.len());
        assert!(SCENE_SOFTWARE_FOLDERS.iter().all(|f| SOFTWARE_FOLDERS.contains(f)));
        assert!(SOFTWARE_RENDER_FOLDERS.iter().all(|(f, _)| SOFTWARE_FOLDERS.contains(f)));
    }

    #[test]
    fn scene_folder_names_are_validated() {
        assert!(validate_scene_folder_name("SCENE001").is_ok());
        assert!(validate_scene_folder_name("").is_err());
        assert!(validate_scene_folder_name("_PROJECT").is_err());
    }
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    #[test]
    fn moves_category_and_path_of_matching_backups_only() {
        let dir = std::env::temp_dir().join(format!("rayhub_backups_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, category: &str, path: &str| {
            let json = serde_json::json!({ "id": name, "category": category, "path": path });
            fs::write(dir.join(format!("{}.json", name)), json.to_string()).unwrap();
        };
        write("a", "Clients", r"E:\Projects\clients\Promo");
        write("b", "Personal", r"E:\Projects\Personal\Logo");
        write("c", "Clients", r"D:\Elsewhere\Old");

        assert_eq!(move_backups_category_in(&dir, r"E:\Projects\", "Clients", "Studio").unwrap(), 2);

        let read = |name: &str| -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(dir.join(format!("{}.json", name))).unwrap()).unwrap()
        };
        assert_eq!(read("a")["category"], "Studio");
        assert_eq!(read("a")["path"], r"E:\Projects\Studio\Promo"); // case-insensitive prefix match
        assert_eq!(read("b")["category"], "Personal");
        assert_eq!(read("c")["category"], "Studio");
        assert_eq!(read("c")["path"], r"D:\Elsewhere\Old"); // outside the projects dir: path kept

        let _ = fs::remove_dir_all(&dir);
    }
}

#[tauri::command]
fn move_backups_category(
    projects_dir: String,
    old_category: String,
    new_category: String,
    app_handle: tauri::AppHandle,
) -> Result<u32, String> {
    let backup_dir = app_handle
        .path_resolver()
        .app_data_dir()
        .ok_or("Failed to get app data dir")?
        .join("project-backups");
    move_backups_category_in(&backup_dir, &projects_dir, &old_category, &new_category)
}

#[tauri::command]
fn delete_project_backup(
    project_id: String,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    let backup_path = app_handle
        .path_resolver()
        .app_data_dir()
        .ok_or("Failed to get app data dir")?
        .join("project-backups")
        .join(format!("{}.json", project_id));

    if backup_path.exists() {
        fs::remove_file(&backup_path)
            .map_err(|e| format!("Failed to delete backup: {}", e))?;
    }

    Ok(())
}

// Command to show window after WebView is ready
#[tauri::command]
fn show_main_window(window: tauri::Window) {
    let _ = window.show();
}

// Set DWM window corner preference and disable border (Windows 11)
#[cfg(target_os = "windows")]
fn set_window_corners_internal(window: &tauri::Window, rounded: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWCP_ROUND, DWMWCP_DONOTROUND};
    
    if let Ok(hwnd) = window.hwnd() {
        let hwnd = HWND(hwnd.0 as isize);
        let preference = if rounded { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
        
        unsafe {
            // Set corner preference
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &preference as *const _ as *const _,
                std::mem::size_of_val(&preference) as u32,
            );
            
            // Disable window border (Windows 11 Build 22000+)
            // DWMWA_COLOR_NONE = 0xFFFFFFFE
            let no_border: u32 = 0xFFFFFFFE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &no_border as *const _ as *const _,
                std::mem::size_of_val(&no_border) as u32,
            );
        }
    }
}



// Tauri command to set window corners (rounded or square)
#[cfg(target_os = "windows")]
#[tauri::command]
fn set_window_corners(window: tauri::Window, rounded: bool) {
    set_window_corners_internal(&window, rounded);
}

#[cfg(not(target_os = "windows"))]
#[tauri::command]
fn set_window_corners(_window: tauri::Window, _rounded: bool) {
    // No-op on non-Windows platforms
}

/// Icon of an executable as a PNG data URL (software tiles, custom launcher items, tree folders)
#[tauri::command]
async fn get_exe_icon(path: String, size: Option<u32>) -> Result<String, String> {
    let size = size.unwrap_or(exe_icon::DEFAULT_ICON_SIZE);
    tauri::async_runtime::spawn_blocking(move || exe_icon::extract_png_data_url(&path, size))
        .await
        .map_err(|e| e.to_string())?
}

fn main() {
    let context = tauri::generate_context!();
    let identifier = context.config().tauri.bundle.identifier.clone();

    // Already running: its window was brought to the front, this copy exits before creating anything
    if !single_instance::acquire(&identifier) {
        return;
    }

    // Set WebView2 default background to transparent to prevent white corners
    std::env::set_var("WEBVIEW2_DEFAULT_BACKGROUND_COLOR", "00000000");

    tauri::Builder::default()

        .setup(move |app| {
            let window = app.get_window("main").unwrap();

            // First, so a second launch finds the window as early as possible
            single_instance::mark_main_window(&window, &identifier);

            // Apply startup settings (which may maximize the window)
            apply_window_startup_settings(&window, &app.handle());
            
            // Apply DWM corners based on final window state
            // Use square corners if maximized, rounded otherwise
            let is_maximized = window.is_maximized().unwrap_or(false);
            set_window_corners_internal(&window, !is_maximized);

            // ffmpeg for media previews: cleanup of interrupted installs + first search, both off this thread;
            // search again whenever the window gets focus (ffmpeg installed or removed meanwhile)
            media_tools::startup(&app.handle());
            let focus_handle = app.handle();
            window.on_window_event(move |event| {
                if let tauri::WindowEvent::Focused(true) = event {
                    media_tools::refresh_in_background(&focus_handle);
                }
            });

            // Don't show window here - let JS call show_main_window when ready
            // This prevents the white flash while WebView content loads
            Ok(())
        })


        .invoke_handler(tauri::generate_handler![
            file_drag::start_file_drag,
            image_thumbnail::get_image_thumbnail,
            media_preview::get_video_thumbnail,
            media_preview::start_scrub,
            media_preview::cancel_scrub,
            media_preview::clear_media_preview_cache,
            media_tools::get_media_tools_status,
            media_tools::refresh_media_tools,
            media_tools::download_ffmpeg,
            media_tools::cancel_ffmpeg_download,
            create_project,
            add_software_to_project,
            remove_software_from_project,
            load_projects,
            update_project,
            rename_project_folder,
            delete_project,
            launch_software,
            launch_software_without_project,
            open_in_explorer,
            reveal_in_explorer,
            open_file,
            copy_file_to_clipboard,
            rename_attachment_folder,
            open_file_with_tracking,
            open_resolve_version,
            setup_compose_only_software,
            get_folder_structure,
            set_project_thumbnail,
            set_scene_preview,
            set_shot_preview,
            get_project_versions,
            extract_blend_thumbnail,
            extract_psd_thumbnail,
            extract_c4d_thumbnail,
            get_file_mtime,
            cleanup_backup_files,
            delete_shot_files,
            delete_scene_files,
            move_version_to_shot,
            copy_version_to_shot,
            get_directory_size,
            get_file_size,
            open_url,
            open_links_in_browser,
            fetch_page_title,
            start_watching_project,
            stop_watching_project,
            save_feedback,
            save_project_file,
            copy_attachment,
            save_attachment_bytes,
            paste_clipboard_image,
            get_clipboard_file_path,
            read_feedback,
            read_feedback_full,
            check_shot_files_accessible,
            rename_shot_files,
            rename_shot_thumbnails,
            count_shot_files,
            count_asset_files,
            delete_asset_files,
            rename_asset_files,
            rename_asset_thumbnails,
            count_scene_files,
            rename_scene_files,
            rename_scene_thumbnails,
            create_scene_folders,
            create_shot_folders,
            create_global_compose_shot_folders,
            trash_attachments,
            rename_scene_folders,
            rename_shot_folders,
            time_tracking::start_time_tracking,
            time_tracking::stop_time_tracking,
            time_tracking::pause_time_tracking,
            time_tracking::resume_time_tracking,
            time_tracking::get_active_sessions,
            time_tracking::is_session_focused,
            time_tracking::increment_software_stats,
            time_tracking::check_process_alive,
            time_tracking::check_process_alive_for_software,
            time_tracking::get_session_status,
            time_tracking::update_session_pid,
            time_tracking::migrate_to_child_process,
            time_tracking::get_focus_summary,
            get_project_outputs,
            get_available_monitors,
            set_window_to_monitor,
            is_position_valid,
            reset_window_position,
            ensure_category_folder,
            rename_category_folder,
            scan_projects_in_folder,
            move_projects_to_category,
            remove_empty_folder,
            save_window_config,
            show_main_window,
            set_window_corners,
            backup_project_json,
            get_archived_backups,
            delete_project_backup,
            move_backups_category,
            updater::check_for_update,
            updater::install_portable_update,
            get_exe_icon,
            nullconverter::detect_null_converter,
            nullconverter::launch_null_converter,
        ])

        .run(context)
        .expect("error while running tauri application");
}
#[cfg(test)]
mod perf_tests {
    use super::*;
    use std::time::Instant;

    /// Manual timing on real projects: `cargo test perf_real_projects -- --ignored --nocapture`
    /// (set NULLSPACE_PROJECTS_DIR, default E:\Projects\nullSpace)
    #[test]
    #[ignore]
    fn perf_real_projects() {
        let root = std::env::var("NULLSPACE_PROJECTS_DIR").unwrap_or_else(|_| r"E:\Projects\nullSpace".to_string());
        for category in fs::read_dir(&root).unwrap().flatten().filter(|e| e.path().is_dir()) {
            let cat_path = category.path().to_string_lossy().to_string();
            let t = Instant::now();
            let scan = tauri::async_runtime::block_on(scan_projects_in_folder(cat_path.clone(), None)).unwrap();
            println!("[PERF] scan {}: {} projects, {} unreadable, {} ms",
                cat_path, scan.projects.len(), scan.unreadable.len(), t.elapsed().as_millis());
            for p in &scan.projects {
                let t = Instant::now();
                let versions = tauri::async_runtime::block_on(get_project_versions(p.path.clone())).map(|v| v.len());
                let tv = t.elapsed().as_millis();
                let t = Instant::now();
                let outputs = tauri::async_runtime::block_on(get_project_outputs(p.path.clone(), None, None, None)).map(|o| o.len());
                let to = t.elapsed().as_millis();
                println!("[PERF]   {:<24} versions {:?} {} ms | outputs {:?} {} ms", p.name, versions, tv, outputs, to);
            }
        }
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;

    fn file(dir: &str, name: &str, modified: u64) -> OutputFile {
        let path = format!(r"{}\{}", dir, name);
        OutputFile {
            name: name.to_string(),
            path: path.clone(),
            software: "blender".to_string(),
            render_type: "preview".to_string(),
            created_at: 1,
            size: 10,
            is_sequence: false,
            frame_range: None,
            frame_count: None,
            missing_frames: None,
            id: path,
            modified: Some(modified),
            preview_frames: None,
        }
    }

    fn sequences(out: &[OutputFile]) -> Vec<&OutputFile> {
        out.iter().filter(|f| f.is_sequence).collect()
    }

    #[test]
    fn groups_sequence_with_id_modified_and_preview_frames() {
        let dir = r"C:\p\Render\Preview";
        let files: Vec<OutputFile> = (1..=40u32)
            .map(|n| file(dir, &format!("shot_{:04}.png", n), 1000 + n as u64))
            .chain(std::iter::once(file(dir, "movie.mp4", 5)))
            .collect();
        let out = group_sequences(files);
        assert_eq!(out.len(), 2);
        let seq = sequences(&out)[0];
        assert_eq!(seq.name, "shot.0001-0040.png");
        assert_eq!(seq.path, dir);
        assert_eq!(seq.frame_range.as_deref(), Some("0001-0040"));
        assert_eq!(seq.frame_count, Some(40));
        assert_eq!(seq.missing_frames, None);
        assert_eq!(seq.size, 400);
        assert_eq!(seq.modified, Some(1040));
        assert_eq!(seq.id, format!("{}\0shot\0\0png\0blender\0preview", dir));
        let frames = seq.preview_frames.as_ref().expect("preview frames");
        assert_eq!(frames.len(), 16);
        assert_eq!(frames[0], PreviewFrame { name: "shot_0001.png".into(), frame: 1, modified: 1001 });
        assert_eq!(frames[15].frame, 40);
        assert!(frames.windows(2).all(|w| w[0].frame < w[1].frame));

        let movie = out.iter().find(|f| !f.is_sequence).expect("movie");
        assert_eq!(movie.id, format!(r"{}\movie.mp4", dir));
        assert_eq!(movie.modified, Some(5));
        assert!(movie.preview_frames.is_none());
    }

    #[test]
    fn id_is_stable_while_rendering() {
        let dir = r"C:\p\Render\Final";
        let a = group_sequences((1..=3).map(|n| file(dir, &format!("beauty.{:04}.exr", n), 1)).collect());
        let b = group_sequences((1..=9).map(|n| file(dir, &format!("beauty.{:04}.exr", n), 1)).collect());
        assert_ne!(a[0].name, b[0].name);
        assert_eq!(a[0].id, b[0].id);
    }

    #[test]
    fn duplicate_frame_numbers_count_once() {
        let dir = r"C:\p\out";
        let files = vec![
            file(dir, "shot_001.png", 1),
            file(dir, "shot_0001.png", 9),
            file(dir, "shot_002.png", 2),
            file(dir, "shot_003.png", 3),
        ];
        let out = group_sequences(files);
        assert_eq!(out.len(), 1);
        let seq = &out[0];
        assert_eq!(seq.frame_count, Some(3));
        assert_eq!(seq.size, 40);
        let frames = seq.preview_frames.as_ref().expect("frames");
        assert_eq!(frames.len(), 3);
        // The newest file stands for the duplicated number
        assert_eq!(frames[0].name, "shot_0001.png");

        // Two files with one number are not a sequence
        let out = group_sequences(vec![file(dir, "a_001.png", 1), file(dir, "a_0001.png", 2)]);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|f| !f.is_sequence));
    }

    #[test]
    fn single_numbered_file_and_videos_stay_standalone() {
        let dir = r"C:\p\out";
        let out = group_sequences(vec![file(dir, "solo_0001.png", 1), file(dir, "clip_0001.mp4", 1), file(dir, "clip_0002.mp4", 1)]);
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|f| !f.is_sequence && f.id == f.path));
    }

    #[test]
    fn missing_frames_ranges() {
        assert_eq!(detect_missing_frames(&[1, 2, 3]), None);
        assert_eq!(detect_missing_frames(&[1, 3, 4, 9]), Some("0002, (0005-0008)".to_string()));
        assert_eq!(detect_missing_frames(&[]), None);
        assert_eq!(detect_missing_frames(&[5]), None);
        // Capped after 10 ranges
        let frames: Vec<u32> = (0..30).map(|i| i * 2).collect();
        let text = detect_missing_frames(&frames).expect("missing");
        assert_eq!(text.matches(", ").count(), 10);
        assert!(text.starts_with("0001, 0003"));
        assert!(text.ends_with(", …"));
        // Edge of u32
        assert_eq!(detect_missing_frames(&[u32::MAX - 2, u32::MAX]), Some(format!("{:04}", u32::MAX - 1)));
    }

    #[test]
    fn huge_frame_range_is_cheap() {
        let dir = r"C:\p\out";
        let out = group_sequences(vec![file(dir, "shot_001.png", 1), file(dir, "shot_002.png", 1), file(dir, "shot_20241115.png", 1)]);
        assert_eq!(out.len(), 1);
        let seq = &out[0];
        assert_eq!(seq.frame_range.as_deref(), Some("0001-20241115"));
        assert_eq!(seq.frame_count, Some(3));
        assert_eq!(seq.missing_frames.as_deref(), Some("(0003-20241114)"));
        let frames: Vec<u32> = seq.preview_frames.as_ref().expect("frames").iter().map(|f| f.frame).collect();
        assert_eq!(frames, vec![1, 2, 20241115]);
    }

    #[test]
    fn preview_frame_picking() {
        let all: Vec<u32> = (0..10).collect();
        assert_eq!(pick_preview_frames(&all), (0..10).collect::<Vec<_>>());
        assert!(pick_preview_frames(&[]).is_empty());

        // 1..=151: targets 1, 11, 21, … exactly
        let frames: Vec<u32> = (1..=151).collect();
        let picked: Vec<u32> = pick_preview_frames(&frames).into_iter().map(|i| frames[i]).collect();
        assert_eq!(picked, (0..16).map(|i| 1 + 10 * i).collect::<Vec<u32>>());

        // With gaps the nearest existing frame is taken, never twice
        let frames: Vec<u32> = (0..100).filter(|n| n % 7 != 3).collect();
        let picked = pick_preview_frames(&frames);
        assert_eq!(picked.len(), 16);
        assert_eq!(picked[0], 0);
        assert_eq!(picked[15], frames.len() - 1);
        assert!(picked.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn scan_lists_only_media() {
        let dir = std::env::temp_dir().join(format!("nullspace_outputs_media_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(dir.join("sub")).expect("dir");
        for name in [
            "comp.aep", "build.jsx", "notes.txt", "Thumbs.db", "README", "render.exr.tmp", ".hidden.png",
            "final.MOV", "shot_0001.exr", "shot_0002.exr", "mix.wav",
        ] {
            fs::write(dir.join(name), b"x").expect("write");
        }
        fs::write(dir.join("sub").join("ref.webp"), b"x").expect("write");

        let mut outputs = Vec::new();
        scan_output_dir_recursive(&dir, "AfterEffects", "final", &mut outputs, 0, &None, &None);
        let mut names: Vec<&str> = outputs.iter().map(|f| f.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["final.MOV", "mix.wav", "ref.webp", "shot_0001.exr", "shot_0002.exr"]);

        let grouped = group_sequences(outputs);
        assert_eq!(grouped.len(), 4);
        assert_eq!(grouped.iter().filter(|f| f.is_sequence).count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_media_by_extension() {
        assert!(is_output_media("image_ref.png.jpg"));
        assert!(is_output_media("SHOT.EXR"));
        assert!(!is_output_media("render.exr.tmp"));
        assert!(!is_output_media("README"));
        assert!(!is_output_media("trailing."));
        assert!(!is_output_media("scene.blend"));
    }

    #[test]
    fn scan_fills_id_and_modified() {
        let dir = std::env::temp_dir().join(format!("nullspace_outputs_test_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).expect("dir");
        for n in 1..=3 {
            fs::write(dir.join(format!("comp_{:04}.jpg", n)), b"x").expect("write");
        }
        fs::write(dir.join("final.mov"), b"xx").expect("write");
        let mut outputs = Vec::new();
        scan_output_dir_recursive(&dir, "AfterEffects", "final", &mut outputs, 0, &None, &None);
        assert_eq!(outputs.len(), 4);
        assert!(outputs.iter().all(|f| f.id == f.path && f.modified.map_or(false, |m| m > 0)));

        let grouped = group_sequences(outputs);
        assert_eq!(grouped.len(), 2);
        let seq = grouped.iter().find(|f| f.is_sequence).expect("sequence");
        assert_eq!(seq.software, "after-effects");
        assert_eq!(seq.path, dir.to_string_lossy());
        let frames = seq.preview_frames.as_ref().expect("frames");
        assert_eq!(frames.len(), 3);
        assert!(frames.iter().all(|f| dir.join(&f.name).is_file() && f.modified > 0));
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Real Recycle Bin round trip on a throwaway project in %TEMP% — never on user data.
/// Ignored by default (it puts items into the Recycle Bin): `cargo test recycle_bin -- --ignored --nocapture`.
/// Prints the test root; the items it moved to the Recycle Bin all come from under that root.
#[cfg(test)]
mod recycle_bin_tests {
    use super::*;

    fn write(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"nullspace recycle bin test").unwrap();
    }

    fn metadata(project_dir: &Path, scenes: &[(u32, &str)]) {
        let scenes: Vec<serde_json::Value> = scenes
            .iter()
            .map(|(n, name)| serde_json::json!({
                "id": format!("scene-{}", n), "number": n, "name": name,
                "todos": [], "notes": [], "browserTabs": [], "links": []
            }))
            .collect();
        let project = serde_json::json!({
            "id": "test-project", "name": "Lion", "description": "",
            "path": project_dir.to_string_lossy(), "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z", "status": "active", "tags": [], "software": [],
            "notes": [], "browserTabs": [], "folderStructure": [],
            "hasScenes": true, "hasShots": true, "scenes": scenes
        });
        fs::create_dir_all(project_dir).unwrap();
        fs::write(project_dir.join(".project-metadata.json"), serde_json::to_string(&project).unwrap()).unwrap();
    }

    #[test]
    #[ignore]
    fn recycle_bin_round_trip_on_temp_project() {
        let root = std::env::temp_dir().join(format!("nullspace_bin_test_{}", uuid::Uuid::new_v4().simple()));
        let proj = root.join("Lion");
        // Same layout and the same file names outside the project: must never be touched
        let neighbour = root.join("Neighbour");
        println!("TEST ROOT: {}", root.display());

        metadata(&proj, &[(1, "RUNB"), (2, "???")]);
        let shot10_v1 = proj.join("Blender/RUNB/LION_RUNB_SH010_v001.blend");
        let shot10_v2 = proj.join("Houdini/RUNB/LION_RUNB_SH010_v002.hip");
        let shot20_v1 = proj.join("Blender/RUNB/LION_RUNB_SH020_v001.blend");
        let shot10_render = proj.join("Blender/RUNB/Render/Preview/010/frame_0001.png");
        let shot20_render = proj.join("Blender/RUNB/Render/Preview/020/frame_0001.png");
        let compose10 = proj.join("_GlobalCompose/RUNB/Output/Final/010/comp_0001.png");
        let thumb10 = proj.join(".thumbnails/scene001/shot010_x.png");
        let asset = proj.join("_GlobalAssets/LION_ASSET_TREE_v001.blend");
        let other_asset = proj.join("_GlobalAssets/LION_ASSET_ROCK_v001.blend");
        let attachment = proj.join("_attachments/task1/img/ref.png");
        let houdini_scene = proj.join("Houdini/RUNB/other.txt");
        for f in [&shot10_v1, &shot10_v2, &shot20_v1, &shot10_render, &shot20_render, &compose10, &thumb10,
                  &asset, &other_asset, &attachment, &houdini_scene] {
            write(f);
        }
        let neighbour_file = neighbour.join("Blender/RUNB/LION_RUNB_SH010_v001.blend");
        let neighbour_attachment = neighbour.join("_attachments/task1/img/ref.png");
        write(&neighbour_file);
        write(&neighbour_attachment);

        let run = |f: std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>>| {
            tauri::async_runtime::block_on(f)
        };
        let p = proj.to_string_lossy().to_string();

        // 1. Shot 10: versions, render folder and compose folder go; shot 20, thumbnails cache and neighbour stay
        let pp = p.clone();
        let n = run(Box::pin(async move { trash_shot_files(pp, 10, 1, 0).await.map(|n| n.to_string()) })).unwrap();
        assert_eq!(n, "2");
        assert!(!shot10_v1.exists() && !shot10_v2.exists(), "shot 10 versions must be gone");
        assert!(!shot10_render.parent().unwrap().exists(), "shot 10 render folder must be gone");
        assert!(!compose10.parent().unwrap().exists(), "shot 10 compose folder must be gone");
        assert!(!thumb10.exists(), "thumbnail cache is deleted for good");
        assert!(shot20_v1.exists() && shot20_render.exists(), "shot 20 must stay");
        assert!(neighbour_file.exists(), "files outside the project must stay");

        // 2. Asset TREE goes, ROCK stays
        let pp = p.clone();
        run(Box::pin(async move { trash_asset_files(pp, "tree".into(), 0).await.map(|n| n.to_string()) })).unwrap();
        assert!(!asset.exists() && other_asset.exists());

        // 3. Attachments: a path outside the project's _attachments is refused and left alone
        let pp = p.clone();
        let outside = neighbour_attachment.to_string_lossy().to_string();
        let r = run(Box::pin(async move { trash_attachment_files(pp, vec![outside], 0).await.map(|n| n.to_string()) }));
        assert!(r.is_err() && neighbour_attachment.exists(), "outside attachment must be refused: {:?}", r);
        let pp = p.clone();
        // Forward slashes, as the frontend stores attachment paths
        let inside = attachment.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
        run(Box::pin(async move { trash_attachment_files(pp, vec![inside], 0).await.map(|n| n.to_string()) })).unwrap();
        assert!(!attachment.exists());

        // 4. Software: an empty name is refused (it would be the project folder); Houdini goes
        let pp = p.clone();
        let r = run(Box::pin(async move { remove_software_folder(pp, String::new(), 0).await.map(|_| String::new()) }));
        assert!(r.is_err() && proj.join(".project-metadata.json").exists(), "empty software name must be refused");
        let pp = p.clone();
        run(Box::pin(async move { remove_software_folder(pp, "houdini".into(), 0).await.map(|_| String::new()) })).unwrap();
        assert!(!proj.join("Houdini").exists() && proj.join("Blender").exists());

        // 5. A scene whose folder name sanitizes to "" must not take the software folders with it
        let pp = p.clone();
        run(Box::pin(async move { trash_scene_files(pp, 2, 0).await.map(|n| n.to_string()) })).unwrap();
        assert!(proj.join("Blender/RUNB").exists() && proj.join("_GlobalCompose").exists(), "empty scene name must not delete folders");

        // 6. Scene RUNB: its folders go
        let pp = p.clone();
        run(Box::pin(async move { trash_scene_files(pp, 1, 0).await.map(|n| n.to_string()) })).unwrap();
        assert!(!proj.join("Blender/RUNB").exists() && !proj.join("_GlobalCompose/RUNB").exists());
        assert!(proj.join("Blender").exists(), "the software folder itself stays");

        // 7. Project: a folder without metadata is refused; a missing one is fine; the project goes
        let nb = neighbour.to_string_lossy().to_string();
        let r = run(Box::pin(async move { trash_project_folder(nb, 0).await.map(|_| String::new()) }));
        assert!(r.is_err() && neighbour.exists(), "a folder without .project-metadata.json must be refused");
        let missing = root.join("Missing").to_string_lossy().to_string();
        run(Box::pin(async move { trash_project_folder(missing, 0).await.map(|_| String::new()) })).unwrap();
        let pp = p.clone();
        run(Box::pin(async move { trash_project_folder(pp, 0).await.map(|_| String::new()) })).unwrap();
        assert!(!proj.exists());
        assert!(neighbour_file.exists() && neighbour_attachment.exists(), "neighbour must be untouched at the end");

        // The neighbour is ordinary test data: delete it normally; the Recycle Bin items are checked outside
        fs::remove_dir_all(&root).unwrap();
    }
}
