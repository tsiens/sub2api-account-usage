use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

fn install_root() -> Result<PathBuf, String> {
    std::env::current_exe()
        .map_err(|error| format!("获取安装目录失败：{error}"))?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "无法获取安装目录。".into())
}

pub fn user_path() -> Result<PathBuf, String> {
    Ok(install_root()?.join("models.user.json"))
}

const DELETE: &str = "$delete";
const REMOVE: &str = "$remove";

fn identity(value: &Value, suppliers: bool) -> Result<String, String> {
    let object = value.as_object().ok_or("模型清单条目必须是对象。")?;
    if suppliers {
        let provider = object
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("codex");
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or("供应商缺少名称。")?;
        Ok(format!("{provider}\0{name}"))
    } else {
        object
            .get("slug")
            .or_else(|| object.get("modelName"))
            .or_else(|| object.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| "模型缺少标识。".into())
    }
}

fn validate_items(items: &[Value], suppliers: bool) -> Result<(), String> {
    let mut seen = HashSet::new();
    for item in items {
        let key = identity(item, suppliers)?;
        if !seen.insert(key) {
            return Err("模型清单包含重复的供应商或模型标识。".into());
        }
        if suppliers {
            if let Some(models) = item.get("models") {
                let models = models.as_array().ok_or("供应商 models 必须是数组。")?;
                validate_items(models, false)?;
            }
        }
    }
    Ok(())
}

fn merge_object(base: &mut Value, patch: &Value, supplier: bool) -> Result<(), String> {
    let changes = patch.as_object().ok_or("自定义条目必须是对象。")?;
    if !base.is_object() {
        *base = json!({});
    }
    let object = base.as_object_mut().expect("object initialized");
    if let Some(removals) = changes.get(REMOVE) {
        for key in removals.as_array().ok_or("$remove 必须是字段名数组。")? {
            let key = key.as_str().ok_or("$remove 只能包含字段名。")?;
            if (supplier && matches!(key, "provider" | "name"))
                || (!supplier
                    && matches!(key, "slug" | "modelName" | "id")
                    && object.contains_key(key))
            {
                return Err("不能删除供应商或模型的标识字段。".into());
            }
            object.remove(key);
        }
    }
    for (key, value) in changes {
        if key == REMOVE || key == DELETE {
            continue;
        }
        if supplier && key == "models" {
            let patches = value.as_array().ok_or("自定义 models 必须是数组。")?;
            validate_items(patches, false)?;
            let target = object.entry("models").or_insert_with(|| json!([]));
            let models = target.as_array_mut().ok_or("内置 models 必须是数组。")?;
            merge_items(models, patches, false)?;
        } else if value.is_object() {
            let target = object.entry(key.clone()).or_insert_with(|| json!({}));
            merge_object(target, value, false)?;
        } else {
            object.insert(key.clone(), value.clone());
        }
    }
    Ok(())
}

fn merge_items(base: &mut Vec<Value>, patches: &[Value], suppliers: bool) -> Result<(), String> {
    validate_items(base, suppliers)?;
    validate_items(patches, suppliers)?;
    for patch in patches {
        let key = identity(patch, suppliers)?;
        let position = base
            .iter()
            .position(|item| identity(item, suppliers).ok().as_ref() == Some(&key));
        let delete = patch.get(DELETE).and_then(Value::as_bool).unwrap_or(false);
        if delete {
            if let Some(index) = position {
                base.remove(index);
            }
        } else if let Some(index) = position {
            merge_object(&mut base[index], patch, suppliers)?;
        } else {
            let mut item = json!({});
            merge_object(&mut item, patch, suppliers)?;
            base.push(item);
        }
    }
    Ok(())
}

pub fn merge_manifest(base: &Value, patch: &Value) -> Result<Value, String> {
    let mut suppliers = base.as_array().ok_or("内置模型清单必须是数组。")?.clone();
    let patches = patch.as_array().ok_or("自定义模型清单必须是数组。")?;
    merge_items(&mut suppliers, patches, true)?;
    Ok(Value::Array(suppliers))
}

pub fn merge_source_models(
    supplier: &Value,
    models: Vec<Value>,
    patch: &Value,
) -> Result<Vec<Value>, String> {
    let key = identity(supplier, true)?;
    let mut merged = models;
    if let Some(entry) = patch
        .as_array()
        .ok_or("自定义模型清单必须是数组。")?
        .iter()
        .find(|entry| identity(entry, true).ok().as_ref() == Some(&key))
    {
        if let Some(model_patch) = entry.get("models") {
            merge_items(
                &mut merged,
                model_patch.as_array().ok_or("自定义 models 必须是数组。")?,
                false,
            )?;
        }
    }
    Ok(merged)
}

pub fn load_user(path: &Path) -> Result<Value, String> {
    match fs::read_to_string(path) {
        Ok(content) => {
            let data: Value = serde_json::from_str(content.trim_start_matches('\u{feff}'))
                .map_err(|_| "自定义模型清单不是有效 JSON。")?;
            validate_items(data.as_array().ok_or("自定义模型清单必须是数组。")?, true)?;
            Ok(data)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!([])),
        Err(error) => Err(format!("读取自定义模型清单失败：{error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Value {
        json!([
            {"provider":"codex", "name":"DeepSeek", "models":[
                {"slug":"flash", "context":100, "settings":{"mode":"old", "removed":true}, "prompt":"old"},
                {"slug":"pro", "context":200}
            ]},
            {"provider":"codex", "name":"Online", "source":"https://example.org/models"}
        ])
    }

    #[test]
    fn source_models_apply_custom_fields_after_fetch_and_preserve_new_fields() {
        let supplier =
            json!({"provider":"codex", "name":"Online", "source":"https://example.org/models"});
        let patch = json!([{"provider":"codex", "name":"Online", "models":[
            {"slug":"flash", "context":123}, {"slug":"old", "$delete":true},
            {"slug":"custom", "context":10}
        ]}]);
        let remote = vec![
            json!({"slug":"flash", "context":200, "new":true}),
            json!({"slug":"old"}),
        ];
        let actual = merge_source_models(&supplier, remote, &patch).unwrap();
        assert_eq!(
            actual,
            vec![
                json!({"slug":"flash", "context":123, "new":true}),
                json!({"slug":"custom", "context":10})
            ]
        );
    }

    #[test]
    fn null_is_a_value_removal_is_explicit_and_duplicates_are_rejected() {
        let result = merge_manifest(
            &base(),
            &json!([{"provider":"codex", "name":"DeepSeek", "models":[
                {"slug":"flash", "prompt":null, "$remove":["context"]}
            ]}]),
        )
        .unwrap();
        assert!(result[0]["models"][0]["prompt"].is_null());
        assert!(result[0]["models"][0].get("context").is_none());
        assert!(
            merge_manifest(&base(), &json!([{"name":"DeepSeek"}, {"name":"DeepSeek"}])).is_err()
        );
    }
}
