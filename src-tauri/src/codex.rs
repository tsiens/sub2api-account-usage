use crate::store::{append_log, data_directory};
use serde_json::{json, Value};
use std::{
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CODEX_CONFIG_REL: &str = ".codex/config.toml";

#[tauri::command]
pub async fn restart_codex() -> Result<String, String> {
    tokio::task::spawn_blocking(crate::codex_desktop::restart)
        .await
        .map_err(|error| format!("重启 Codex 任务失败：{error}"))?
}

fn codex_config_path() -> Result<PathBuf, String> {
    dirs::home_dir()
        .map(|home| home.join(CODEX_CONFIG_REL))
        .ok_or_else(|| "无法获取用户主目录。".into())
}

#[tauri::command]
pub fn open_codex_config() -> Result<(), String> {
    let path = codex_config_path()?;
    if !path.exists() {
        return Err("~/.codex/config.toml 不存在。".into());
    }
    open_path(&path)
}

fn open_path(path: &Path) -> Result<(), String> {
    let operation: Vec<u16> = "open\0".encode_utf16().collect();
    let file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize <= 32 {
        return Err("无法使用系统默认程序打开文件。".into());
    }
    Ok(())
}

#[tauri::command]
pub fn open_custom_models() -> Result<(), String> {
    let path = crate::model_overrides::user_path()?;
    if !path.exists() {
        use std::io::Write;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => file
                .write_all(b"[]\n")
                .map_err(|error| format!("创建自定义清单失败：{error}"))?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("创建自定义清单失败：{error}")),
        }
    }
    open_path(&path)
}

fn app_data_dir(app: &str) -> PathBuf {
    data_directory().join("provider").join(app)
}

fn models_path() -> PathBuf {
    dirs::home_dir()
        .map(|home| home.join(".codex").join("models.json"))
        .unwrap_or_else(|| app_data_dir("codex").join("models.json"))
}

/// 模型网络 source 的本地缓存文件，供模型树展示时快速读取，
/// 避免每次切换标签页都实时拉取网络。
fn sources_cache_path() -> PathBuf {
    app_data_dir("codex").join("sources-cache.json")
}

/// 打包后，模型清单文件位于 exe 同目录的 _up_/models.json（Tauri 资源目录）。
/// 用 current_exe 获取可执行文件真实路径，避免依赖 PathResolver 的路径解析差异。
fn models_manifest_path() -> Result<PathBuf, String> {
    let exe =
        std::env::current_exe().map_err(|error| format!("获取可执行文件路径失败：{error}"))?;
    Ok(exe
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("_up_")
        .join("models.json"))
}

fn app_backups_dir(app: &str) -> Result<PathBuf, String> {
    let dir = app_data_dir(app).join("backups");
    fs::create_dir_all(&dir).map_err(|error| format!("创建备份目录失败：{error}"))?;
    Ok(dir)
}

#[tauri::command]
pub fn get_codex_config() -> Result<String, String> {
    let path = codex_config_path()?;
    if path.exists() {
        fs::read_to_string(&path).map_err(|error| format!("读取 config.toml 失败：{error}"))
    } else {
        Ok(String::new())
    }
}

#[tauri::command]
pub fn prepare_models() -> Result<(), String> {
    // 模型来源直接读取打包进资源目录的 models/ 文件夹，
    // 这里只需确保输出文件 models.json 的父目录存在。
    if let Some(parent) = models_path().parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建模型目录失败：{error}"))?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CodexAuthMode {
    ApiKey,
    Chatgpt,
}

impl CodexAuthMode {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "apikey" => Ok(Self::ApiKey),
            "chatgpt" => Ok(Self::Chatgpt),
            _ => Err("未知的 Codex 认证模式。".into()),
        }
    }

    fn from_config(doc: &toml_edit::Document) -> Self {
        let provider_auth = doc
            .get("model_providers")
            .and_then(|v| v.as_table_like())
            .and_then(|v| v.get("sub2api"))
            .and_then(|v| v.as_table_like())
            .and_then(|v| v.get("requires_openai_auth"))
            .and_then(|v| v.as_bool());
        if doc.get("forced_login_method").and_then(|v| v.as_str()) == Some("chatgpt")
            && provider_auth == Some(true)
        {
            Self::Chatgpt
        } else {
            Self::ApiKey
        }
    }
}

fn parse_codex_config(text: &str) -> Result<toml_edit::Document, String> {
    // Parser diagnostics can contain user secrets; do not include them in errors or logs.
    text.parse()
        .map_err(|_| "无法解析 Codex 配置，请先检查 config.toml 格式。".into())
}

#[tauri::command]
pub fn get_codex_settings() -> Result<Value, String> {
    let config = get_codex_config()?;
    let doc = parse_codex_config(&config)?;
    let provider = doc
        .get("model_providers")
        .and_then(|value| value.as_table_like())
        .and_then(|value| value.get("sub2api"))
        .and_then(|value| value.as_table_like());
    let auth_mode = match CodexAuthMode::from_config(&doc) {
        CodexAuthMode::ApiKey => "apikey",
        CodexAuthMode::Chatgpt => "chatgpt",
    };
    Ok(json!({
        "authMode": auth_mode,
        "bearerToken": provider.and_then(|p| p.get("experimental_bearer_token")).and_then(|v| v.as_str()).unwrap_or(""),
        "supportsWebsockets": provider.and_then(|p| p.get("supports_websockets")).and_then(|v| v.as_bool()).unwrap_or(false),
    }))
}

#[tauri::command]
pub fn save_codex_config(
    base_url: String,
    bearer_token: String,
    supports_websockets: bool,
    auth_mode: String,
) -> Result<bool, String> {
    let config_path = codex_config_path()?;
    let original = match fs::read_to_string(&config_path) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("读取 config.toml 失败：{error}")),
    };
    let mode = CodexAuthMode::parse(&auth_mode)?;
    let (candidate, mode_changed) = merge_codex_config(
        original.as_deref().unwrap_or(""),
        &base_url,
        &bearer_token,
        supports_websockets,
        mode,
    )?;
    if original.as_deref() != Some(candidate.as_str()) {
        if let Some(content) = &original {
            back_up_content(content, "codex", "config")?;
        }
        write_atomic(&config_path, &candidate)?;
    }
    Ok(mode_changed)
}

fn set_value(table: &mut dyn toml_edit::TableLike, key: &str, mut new_value: toml_edit::Value) {
    if let Some(item) = table.get_mut(key) {
        if let Some(current) = item.as_value_mut() {
            if (current.as_str().is_some() && current.as_str() == new_value.as_str())
                || (current.as_bool().is_some() && current.as_bool() == new_value.as_bool())
            {
                return;
            }
            *new_value.decor_mut() = current.decor().clone();
            *current = new_value;
            return;
        }
    }
    table.insert(key, toml_edit::Item::Value(new_value));
}

fn ensure_table<'a>(
    parent: &'a mut dyn toml_edit::TableLike,
    key: &str,
) -> Result<&'a mut dyn toml_edit::TableLike, String> {
    if parent.get(key).is_none() {
        parent.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    parent
        .get_mut(key)
        .and_then(|item| item.as_table_like_mut())
        .ok_or_else(|| format!("Codex 配置中的 {key} 不是有效的表。"))
}

fn merge_codex_config(
    original: &str,
    base_url: &str,
    bearer_token: &str,
    supports_websockets: bool,
    auth_mode: CodexAuthMode,
) -> Result<(String, bool), String> {
    let mut doc = parse_codex_config(original)?;
    let mode_changed = CodexAuthMode::from_config(&doc) != auth_mode;
    let provider_exists = doc
        .get("model_providers")
        .and_then(|item| item.as_table_like())
        .and_then(|providers| providers.get("sub2api"))
        .is_some();
    let root = doc.as_table_mut();
    // Set up a new installation without changing existing model choices or catalog paths.
    if !provider_exists && root.get("model_provider").is_none() {
        set_value(root, "model_provider", "sub2api".into());
    }
    if !provider_exists && root.get("model_catalog_json").is_none() {
        set_value(root, "model_catalog_json", "~/.codex/models.json".into());
    }
    match auth_mode {
        CodexAuthMode::ApiKey => {
            set_value(root, "preferred_auth_method", "apikey".into());
            set_value(root, "forced_login_method", "api".into());
        }
        CodexAuthMode::Chatgpt => {
            root.remove("preferred_auth_method");
            set_value(root, "forced_login_method", "chatgpt".into());
        }
    }

    let providers = ensure_table(root, "model_providers")?;
    let provider = ensure_table(providers, "sub2api")?;
    if !provider_exists && provider.get("name").is_none() {
        set_value(provider, "name", "AI".into());
    }
    if !provider_exists && provider.get("base_url").is_none() {
        set_value(
            provider,
            "base_url",
            format!("{}/v1", base_url.trim_end_matches('/')).into(),
        );
    }
    if !provider_exists && provider.get("wire_api").is_none() {
        set_value(provider, "wire_api", "responses".into());
    }
    if !provider_exists
        || !bearer_token.is_empty()
        || provider.get("experimental_bearer_token").is_some()
    {
        set_value(provider, "experimental_bearer_token", bearer_token.into());
    }
    if !provider_exists || supports_websockets || provider.get("supports_websockets").is_some() {
        set_value(provider, "supports_websockets", supports_websockets.into());
    }
    match auth_mode {
        CodexAuthMode::Chatgpt => set_value(provider, "requires_openai_auth", true.into()),
        CodexAuthMode::ApiKey => {
            if provider.get("requires_openai_auth").is_some() {
                set_value(provider, "requires_openai_auth", false.into());
            }
        }
    }
    Ok((doc.to_string(), mode_changed))
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("解析 {} 失败：{error}", path.display()))
}

#[tauri::command]
pub async fn list_model_files() -> Result<Value, String> {
    let manifest = read_manifest()?;
    let suppliers = manifest.as_array().cloned().unwrap_or_default();
    let mut files = Vec::new();
    for (index, supplier) in suppliers.iter().enumerate() {
        let name = supplier
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&format!("供应商{}", index + 1))
            .to_string();
        let provider = supplier
            .get("provider")
            .and_then(|v| v.as_str())
            .unwrap_or("codex")
            .to_string();
        let source = supplier
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        let mut error: Option<String> = None;
        let models = if !source.is_empty() {
            match supplier_models(supplier).await {
                Ok(models) => models,
                Err(err) => {
                    error = Some(err);
                    Vec::new()
                }
            }
        } else {
            normalize_models(supplier)
        };

        // 为每个模型注入来源（供应商名），用于唯一锁定同名模型。
        let mut content_models: Vec<Value> = Vec::new();
        for mut model in models {
            if let Some(obj) = model.as_object_mut() {
                obj.insert("sub2api_source".into(), json!(name));
            }
            content_models.push(model);
        }

        files.push(json!({
            "name": name,
            "group": provider,
            "content": json!({ "models": content_models }),
            "error": error,
        }));
    }
    Ok(json!(files))
}

#[tauri::command]
pub fn read_models() -> Result<Value, String> {
    let path = models_path();
    if !path.exists() {
        return Ok(json!({"models": []}));
    }
    let text =
        fs::read_to_string(&path).map_err(|error| format!("读取 models.json 失败：{error}"))?;
    serde_json::from_str(&text).map_err(|error| format!("解析 models.json 失败：{error}"))
}

#[tauri::command]
pub async fn save_models(models: Value) -> Result<(), String> {
    let path = models_path();

    // 勾选条目：支持两种形式——
    //   { sub2api_source, model } 复合键（新），或裸 slug 字符串（旧格式向后兼容）。
    // 复合键用于在多源文件间唯一锁定同名模型。
    let selected: Vec<(String, String)> = models
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    if let Some(slug) = v.as_str() {
                        return Some((String::new(), slug.to_string()));
                    }
                    let source = v
                        .get("sub2api_source")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string();
                    let slug = v
                        .get("model")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string();
                    if slug.is_empty() {
                        None
                    } else {
                        Some((source, slug))
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // 读取模型清单，建立 (source, slug) -> 完整模型对象 的映射。
    // 对带 source 的条目先网络拉取最新，失败回退到内联 models。
    let mut by_slug: std::collections::HashMap<(String, String), Value> =
        std::collections::HashMap::new();
    let manifest = read_manifest()?;
    for supplier in manifest.as_array().cloned().unwrap_or_default() {
        let name = supplier
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let models = supplier_models(&supplier).await?;
        for mut item in models {
            let slug = item
                .get("slug")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if slug.is_empty() {
                continue;
            }
            if let Some(obj) = item.as_object_mut() {
                obj.insert("sub2api_source".into(), json!(name));
            }
            by_slug.insert((name.clone(), slug.clone()), item.clone());
        }
    }

    // 从现有 models.json 补充旧模型：带 sub2api_source 的按 (source, slug) 收录，
    // 否则按 slug 收录到空 source（无法溯源）。
    if path.exists() {
        if let Ok(prev) = read_json(&path) {
            let prev_items = prev
                .get("models")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            for item in prev_items {
                let source = item
                    .get("sub2api_source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let slug = item
                    .get("slug")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.get("id").and_then(|v| v.as_str()))
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if !slug.is_empty() {
                    by_slug
                        .entry((source, slug))
                        .or_insert_with(|| item.clone());
                }
            }
        }
    }

    // 按勾选顺序提取模型（找不到则跳过），并为每个模型记录来源，保证可溯源。
    let mut out_models: Vec<Value> = Vec::new();
    for (source, slug) in &selected {
        if let Some(model) = by_slug.get(&(source.clone(), slug.clone())) {
            let mut model = model.clone();
            if let Some(obj) = model.as_object_mut() {
                obj.insert("sub2api_source".into(), json!(source));
            }
            out_models.push(model);
        } else if source.is_empty() {
            // 旧格式（空 source）也尝试用空 source 无法溯源兜底。
            if let Some(model) = by_slug.get(&(String::new(), slug.clone())) {
                let mut model = model.clone();
                if let Some(obj) = model.as_object_mut() {
                    obj.insert("sub2api_source".into(), json!(""));
                }
                out_models.push(model);
            }
        }
    }

    let text = serde_json::to_string_pretty(&json!({ "models": out_models }))
        .map_err(|error| format!("序列化失败：{error}"))?;
    write_if_changed(&path, &text, "codex", "models")
}

#[tauri::command]
pub fn list_backups(app: String) -> Result<Value, String> {
    let dir = app_backups_dir(&app)?;
    if !dir.exists() {
        return Ok(json!([]));
    }
    let mut items = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let meta = entry.metadata().map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if meta.is_file() {
            items.push(json!({
                "name": name,
                "app": app,
                "size": meta.len(),
            }));
        }
    }
    // 按文件名中的时间戳倒序（最新的在最前），避免按整个文件名排序时
    // "models.*" 与 "config.*" 相互错位。
    items.sort_by(|a, b| {
        fn stamp(name: &str) -> u64 {
            name.rsplit('.')
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0)
        }
        stamp(b["name"].as_str().unwrap_or_default())
            .cmp(&stamp(a["name"].as_str().unwrap_or_default()))
    });
    Ok(json!(items))
}

#[tauri::command]
pub fn preview_backup(app: String, name: String) -> Result<String, String> {
    let path = app_backups_dir(&app)?.join(&name);
    if !path.exists() {
        return Err("备份不存在。".into());
    }
    fs::read_to_string(&path).map_err(|error| format!("读取备份失败：{error}"))
}

#[tauri::command]
pub fn delete_backup(app: String, name: String) -> Result<(), String> {
    let path = app_backups_dir(&app)?.join(&name);
    if !path.exists() {
        return Err("备份不存在。".into());
    }
    fs::remove_file(&path).map_err(|error| format!("删除备份失败：{error}"))
}

#[tauri::command]
pub fn restore_backup(app: String, name: String) -> Result<(), String> {
    let path = app_backups_dir(&app)?.join(&name);
    if !path.exists() {
        return Err("备份不存在。".into());
    }
    let target = restore_target(&app, &name)?;
    let content = fs::read_to_string(&path).map_err(|error| format!("读取备份失败：{error}"))?;
    if app == "codex" && name.starts_with("config.") {
        parse_codex_config(&content)?;
        match fs::read_to_string(&target) {
            Ok(current) if current != content => back_up_content(&current, &app, "config")?,
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("读取当前配置失败：{error}")),
        }
    }
    write_atomic(&target, &content)?;
    append_log(&format!("已从备份还原：{name}"));
    Ok(())
}

fn restore_target(app: &str, name: &str) -> Result<PathBuf, String> {
    if app == "codex" && name.starts_with("config.") {
        codex_config_path()
    } else if app == "codex" && name.starts_with("models.") {
        Ok(models_path())
    } else {
        Err("未知备份类型。".into())
    }
}

fn back_up_content(content: &str, app: &str, kind: &str) -> Result<(), String> {
    let dir = app_backups_dir(app)?;
    back_up_to_directory(&dir, content, kind)
}

fn back_up_to_directory(dir: &Path, content: &str, kind: &str) -> Result<(), String> {
    let mut stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();
    loop {
        let path = dir.join(format!("{kind}.{stamp}.bak"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(mut file) => {
                use std::io::Write;
                return file
                    .write_all(content.as_bytes())
                    .map_err(|error| format!("备份失败：{error}"));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => stamp += 1,
            Err(error) => return Err(format!("备份失败：{error}")),
        }
    }
}

/// 仅当目标文件内容与将写入的新内容不同时才写入；写入后用新内容生成一次备份，
/// 使得每个备份都对应一次保存动作产生的新版本（旧的在上次保存时已备份）。
fn write_if_changed(path: &Path, content: &str, app: &str, kind: &str) -> Result<(), String> {
    let changed = match fs::read_to_string(path) {
        Ok(existing) => existing != content,
        Err(_) => true,
    };
    if !changed {
        return Ok(());
    }
    write_atomic(path, content)?;
    back_up_content(content, app, kind)
}

pub(crate) fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("创建目录失败：{error}"))?;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let mut temporary_name = path.as_os_str().to_os_string();
    temporary_name.push(format!(".sub2api-{}-{stamp}.tmp", std::process::id()));
    let tmp = PathBuf::from(temporary_name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|error| format!("创建临时文件失败：{error}"))?;
    let result = (|| {
        use std::io::Write;
        file.write_all(content.as_bytes())
            .map_err(|error| format!("写入失败：{error}"))?;
        Ok::<(), String>(())
    })();
    drop(file);
    let result = result
        .and_then(|()| fs::rename(&tmp, path).map_err(|error| format!("替换文件失败：{error}")));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 读取打包携带的模型清单 models.json。
fn read_manifest() -> Result<Value, String> {
    let path = models_manifest_path()?;
    append_log(&format!(
        "models manifest: {path:?} exists={}",
        path.exists()
    ));
    if !path.exists() {
        return Ok(json!([]));
    }
    let base = read_json(&path)?;
    let user = crate::model_overrides::load_user(&crate::model_overrides::user_path()?)?;
    crate::model_overrides::merge_manifest(&base, &user)
}

/// 归一化一条清单条目里的模型数组。
fn normalize_models(content: &Value) -> Vec<Value> {
    let array = if let Some(arr) = content.as_array() {
        arr.clone()
    } else if let Some(arr) = content.get("models").and_then(|v| v.as_array()) {
        arr.clone()
    } else {
        Vec::new()
    };
    // 兼容深层结构：某些 source 返回 { "models": { ... } } 之类的嵌套对象。
    array
        .into_iter()
        .flat_map(|v| {
            if let Some(arr) = v.as_array() {
                arr.clone()
            } else {
                vec![v]
            }
        })
        .collect()
}

/// 从网络地址拉取模型文件内容。对于 github.com / raw.githubusercontent.com 的地址，
/// 直连失败后自动用 gh-proxy.org 前缀重试。
async fn fetch_remote_models(source: &str) -> Result<Value, String> {
    let candidate_urls: Vec<String> =
        if source.contains("github.com") || source.contains("raw.githubusercontent.com") {
            vec![source.to_string(), format!("https://gh-proxy.org/{source}")]
        } else {
            vec![source.to_string()]
        };

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| format!("创建网络客户端失败：{error}"))?;

    let mut last_error: Option<String> = None;
    for url in candidate_urls {
        match fetch_remote_once(&client, &url).await {
            Ok(value) => return Ok(value),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| "拉取模型数据失败。".into()))
}

async fn fetch_remote_once(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    use reqwest::header::USER_AGENT;
    let response = client
        .get(url)
        .header(USER_AGENT, "sub2api-account-usage-tauri")
        .send()
        .await
        .map_err(|error| format!("拉取模型数据失败：{error}"))?
        .error_for_status()
        .map_err(|error| format!("拉取模型数据失败：{error}"))?;
    response
        .json()
        .await
        .map_err(|error| format!("解析模型数据失败：{error}"))
}

/// 返回某供应商条目对应的模型数组。有 source 时优先网络拉取最新；失败回退到
/// 条目内联的 models（本地内置数据）。
async fn supplier_models(supplier: &Value) -> Result<Vec<Value>, String> {
    let source = supplier
        .get("source")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let inline = normalize_models(supplier);
    let name = supplier.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if !source.is_empty() {
        // 优先使用缓存中已拉取的最新模型，避免每次切换标签页都访问网络。
        if let Some(cached) = cached_supplier_models(name, source) {
            if !cached.is_empty() {
                let user =
                    crate::model_overrides::load_user(&crate::model_overrides::user_path()?)?;
                return crate::model_overrides::merge_source_models(supplier, cached, &user);
            }
        }
        // 缓存缺失时实时拉取一次作为兜底。
        match fetch_remote_models(source).await {
            Ok(content) => {
                let remote = normalize_models(&content);
                if !remote.is_empty() {
                    let user =
                        crate::model_overrides::load_user(&crate::model_overrides::user_path()?)?;
                    return crate::model_overrides::merge_source_models(supplier, remote, &user);
                }
            }
            Err(error) => append_log(&format!("模型网络拉取失败（{source}）：{error}")),
        }
    }
    Ok(inline)
}

/// 读取某个供应商的缓存模型（sources-cache.json），无缓存则返回 None。
fn cached_supplier_models(name: &str, source: &str) -> Option<Vec<Value>> {
    let path = sources_cache_path();
    let text = fs::read_to_string(&path).ok()?;
    let cache: Value = serde_json::from_str(&text).ok()?;
    let suppliers = cache.get("suppliers")?.as_array()?;
    for supplier in suppliers {
        if supplier.get("name").and_then(|v| v.as_str()) == Some(name)
            && supplier.get("source").and_then(|v| v.as_str()) == Some(source)
        {
            let models = supplier.get("models")?.as_array()?.clone();
            if !models.is_empty() {
                return Some(models);
            }
        }
    }
    None
}

/// 拉取清单中所有带 source 的供应商模型并写入本地缓存。
/// 程序启动和“检查更新”时调用一次，与更新检查节奏保持一致。
pub async fn refresh_model_sources() {
    let manifest = match read_manifest() {
        Ok(manifest) => manifest,
        Err(error) => {
            append_log(&format!("刷新模型 source 失败：{error}"));
            return;
        }
    };
    let suppliers = manifest.as_array().cloned().unwrap_or_default();
    let mut cache_suppliers = Vec::new();
    for supplier in &suppliers {
        let name = supplier
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let source = supplier
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mut entry = json!({ "name": name, "source": source });
        if source.is_empty() {
            let models = normalize_models(supplier);
            if !models.is_empty() {
                entry["models"] = json!(models);
            }
        } else {
            match fetch_remote_models(source).await {
                Ok(content) => {
                    let models = normalize_models(&content);
                    entry["models"] = json!(models);
                }
                Err(error) => {
                    append_log(&format!("模型 source 拉取失败（{name}）：{error}"));
                    // 缓存只保存远端原始数据，避免把用户覆盖项重复应用。
                    if let Some(previous) = cached_supplier_models(&name, source) {
                        entry["models"] = json!(previous);
                    }
                }
            }
        }
        cache_suppliers.push(entry);
    }
    if let Some(parent) = sources_cache_path().parent() {
        let _ = fs::create_dir_all(parent);
    }
    let payload = json!({
        "updated_at": SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "suppliers": cache_suppliers,
    });
    if let Err(error) = fs::write(sources_cache_path(), payload.to_string()) {
        append_log(&format!("写入模型 source 缓存失败：{error}"));
    }
    append_log("模型 source 已刷新并写入缓存");
}

#[cfg(test)]
mod tests {
    use super::{
        back_up_to_directory, merge_codex_config, parse_codex_config, write_atomic, CodexAuthMode,
    };

    const SAMPLE: &str = r#"# personal settings
model = "gpt-6.1-terra"
model_reasoning_effort = "high"
model_provider = "sub2api"
preferred_auth_method = "apikey"
forced_login_method = "api"
model_catalog_json = "~/.codex/models.json"
openai_base_url = "https://preserve.example"

[model_providers.other]
requires_openai_auth = true
experimental_bearer_token = "other-key"

[model_providers.sub2api]
name = "custom name"
base_url = "https://custom.example/v1"
experimental_bearer_token = 'key-with-"quotes"'
wire_api = "responses"
supports_websockets = true # retain comment

[windows]
sandbox = "elevated"
"#;

    #[test]
    fn switch_modes_preserves_other_settings_and_repeated_save_is_unchanged() {
        let key = "key-with-\"quotes\"";
        let (mixed, changed) = merge_codex_config(
            SAMPLE,
            "https://unrelated.example",
            key,
            true,
            CodexAuthMode::Chatgpt,
        )
        .unwrap();
        assert!(changed);
        let parsed = parse_codex_config(&mixed).unwrap();
        assert_eq!(CodexAuthMode::from_config(&parsed), CodexAuthMode::Chatgpt);
        assert!(parsed.get("preferred_auth_method").is_none());
        assert_eq!(parsed["forced_login_method"].as_str(), Some("chatgpt"));
        assert_eq!(
            parsed["model_providers"]["sub2api"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
        assert_eq!(
            parsed["model_providers"]["sub2api"]["base_url"].as_str(),
            Some("https://custom.example/v1")
        );
        assert_eq!(
            parsed["model_providers"]["sub2api"]["experimental_bearer_token"].as_str(),
            Some(key)
        );
        assert_eq!(
            parsed["model_providers"]["other"]["experimental_bearer_token"].as_str(),
            Some("other-key")
        );
        assert_eq!(
            parsed["openai_base_url"].as_str(),
            Some("https://preserve.example")
        );
        assert_eq!(parsed["windows"]["sandbox"].as_str(), Some("elevated"));
        assert!(mixed.contains("# retain comment"));
        let (again, changed) = merge_codex_config(
            &mixed,
            "https://unrelated.example",
            key,
            true,
            CodexAuthMode::Chatgpt,
        )
        .unwrap();
        assert!(!changed);
        assert_eq!(mixed, again);
        let (api, changed) = merge_codex_config(
            &mixed,
            "https://unrelated.example",
            key,
            true,
            CodexAuthMode::ApiKey,
        )
        .unwrap();
        assert!(changed);
        let parsed = parse_codex_config(&api).unwrap();
        assert_eq!(parsed["preferred_auth_method"].as_str(), Some("apikey"));
        assert_eq!(parsed["forced_login_method"].as_str(), Some("api"));
        assert_eq!(
            parsed["model_providers"]["sub2api"]["requires_openai_auth"].as_bool(),
            Some(false)
        );
        assert_eq!(
            parsed["model_providers"]["other"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn new_config_defaults_to_api_key_and_escapes_credentials() {
        let key = "key-with-\"quote";
        let (config, changed) = merge_codex_config(
            "",
            "https://example.com/",
            key,
            false,
            CodexAuthMode::ApiKey,
        )
        .unwrap();
        assert!(!changed);
        let parsed = parse_codex_config(&config).unwrap();
        assert_eq!(CodexAuthMode::from_config(&parsed), CodexAuthMode::ApiKey);
        assert_eq!(
            parsed["model_providers"]["sub2api"]["experimental_bearer_token"].as_str(),
            Some(key)
        );
        assert_eq!(
            parsed["model_providers"]["sub2api"]["base_url"].as_str(),
            Some("https://example.com/v1")
        );
        assert_eq!(
            parsed["model_providers"]["sub2api"]["supports_websockets"].as_bool(),
            Some(false)
        );
    }

    #[test]
    fn key_update_preserves_chatgpt_auth_and_other_config() {
        let (mixed, _) = merge_codex_config(
            SAMPLE,
            "https://example.com",
            "old-key",
            true,
            CodexAuthMode::Chatgpt,
        )
        .unwrap();
        let (updated, changed) = merge_codex_config(
            &mixed,
            "https://other.example",
            "new-key",
            true,
            CodexAuthMode::Chatgpt,
        )
        .unwrap();
        assert!(!changed);
        let parsed = parse_codex_config(&updated).unwrap();
        assert_eq!(
            parsed["model_providers"]["sub2api"]["experimental_bearer_token"].as_str(),
            Some("new-key")
        );
        assert_eq!(
            parsed["model_providers"]["sub2api"]["requires_openai_auth"].as_bool(),
            Some(true)
        );
        assert_eq!(parsed["forced_login_method"].as_str(), Some("chatgpt"));
        assert_eq!(
            parsed["model_providers"]["sub2api"]["base_url"].as_str(),
            Some("https://custom.example/v1")
        );
    }

    #[test]
    fn switching_existing_minimal_provider_does_not_add_unrelated_settings() {
        let original = "forced_login_method = 'api'\npreferred_auth_method = 'apikey'\n[model_providers.sub2api]\nexperimental_bearer_token = 'key'\n";
        let (updated, changed) = merge_codex_config(
            original,
            "https://example.com",
            "key",
            false,
            CodexAuthMode::Chatgpt,
        )
        .unwrap();
        assert!(changed);
        let config = parse_codex_config(&updated).unwrap();
        assert!(config.get("model_provider").is_none());
        assert!(config.get("model_catalog_json").is_none());
        let provider = config["model_providers"]["sub2api"].as_table().unwrap();
        assert_eq!(provider.len(), 2);
        assert_eq!(provider["experimental_bearer_token"].as_str(), Some("key"));
        assert_eq!(provider["requires_openai_auth"].as_bool(), Some(true));
    }

    #[test]
    fn invalid_config_is_rejected_without_exposing_content() {
        let error = merge_codex_config(
            "experimental_bearer_token = \"secret",
            "https://example.com",
            "new",
            false,
            CodexAuthMode::ApiKey,
        )
        .unwrap_err();
        assert!(!error.contains("secret"));
    }

    #[test]
    fn rapid_config_backups_keep_each_previous_version() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "sub2api-backup-test-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        back_up_to_directory(&dir, "first", "config").unwrap();
        back_up_to_directory(&dir, "second", "config").unwrap();
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        assert_eq!(entries.len(), 2);
        assert_eq!(std::fs::read_to_string(&entries[0]).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&entries[1]).unwrap(), "second");
        let target = dir.join("config.toml");
        let existing_tmp = dir.join("config.tmp");
        std::fs::write(&existing_tmp, "keep").unwrap();
        write_atomic(&target, "changed").unwrap();
        write_atomic(&target, &std::fs::read_to_string(&entries[0]).unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&existing_tmp).unwrap(), "keep");
        std::fs::remove_file(target).unwrap();
        std::fs::remove_file(existing_tmp).unwrap();
        for path in entries {
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
