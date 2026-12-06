//! 設定・ボックス・厳選テーブルの保存先(実行ファイルと同じフォルダ内の `data` フォルダ)

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use pokesle_core::box_io::BoxFile;
use pokesle_core::config::{AllSpecialtyMode, Config};
use pokesle_core::evaluate_table::EvaluateTable;
use serde_json::Value;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

const MIGRATED_MARKER: &str = ".migrated";

fn portable_data_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join("data")))
        .unwrap_or_else(|| PathBuf::from("data"))
}

fn legacy_data_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "pokesle-rs").map(|d| d.data_dir().to_path_buf())
}

pub fn dir() -> PathBuf {
    // 見た目の確認用(デバッグ版のみ): 実データを触らないよう保存先を差し替える
    #[cfg(debug_assertions)]
    if let Ok(d) = std::env::var("POKESLE_DEBUG_DATA_DIR") {
        return PathBuf::from(d);
    }
    DATA_DIR
        .get_or_init(|| {
            let dir = portable_data_dir();
            if let Some(legacy) = legacy_data_dir() {
                migrate_legacy_data(&legacy, &dir);
            } else {
                let _ = std::fs::create_dir_all(&dir);
            }
            dir
        })
        .clone()
}

/// 初回起動時のみ、旧保存先(`%APPDATA%\pokesle-rs\data`)から新保存先(`data`)へ移行する。
/// 移動先にすでにファイルがある場合は更新日時・内容・JSON妥当性を三重チェックし、
/// 旧保存先の方が確実に新しい場合のみ置き換える。
fn migrate_legacy_data(src_dir: &Path, dst_dir: &Path) {
    if dst_dir.join(MIGRATED_MARKER).exists() {
        return;
    }
    if std::fs::create_dir_all(dst_dir).is_err() {
        return;
    }

    if src_dir.is_dir() {
        let same_dir = matches!(
            (std::fs::canonicalize(src_dir), std::fs::canonicalize(dst_dir)),
            (Ok(s), Ok(d)) if s == d
        );
        if !same_dir {
            migrate_dir_recursive(src_dir, dst_dir);
        }
    }

    // 初回のみ実行されるよう完了マーカーを作成する
    let _ = std::fs::write(dst_dir.join(MIGRATED_MARKER), b"migrated\n");
}

fn migrate_dir_recursive(src_dir: &Path, dst_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(src_dir) else { return };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == MIGRATED_MARKER || name_str.ends_with(".tmp") {
            continue;
        }

        let src_path = entry.path();
        let dst_path = dst_dir.join(&name);

        if file_type.is_dir() {
            if std::fs::create_dir_all(&dst_path).is_ok() {
                migrate_dir_recursive(&src_path, &dst_path);
            }
        } else if file_type.is_file() && should_migrate_file(&src_path, &dst_path) {
            let _ = copy_file_safely(&src_path, &dst_path);
        }
    }
}

/// 移行元ファイルを移行先へ移動すべきか判定する(更新日時・内容・妥当性の二重・三重チェック)
fn should_migrate_file(src: &Path, dst: &Path) -> bool {
    let Ok(src_meta) = std::fs::metadata(src) else { return false };
    if !src_meta.is_file() {
        return false;
    }

    // 移行先にファイルが存在しない場合
    if !dst.exists() {
        return is_valid_source_file(src, &src_meta);
    }

    // 移行先にすでにファイルが存在する場合:
    // チェック1: 更新日時(modified)を比較し、移行元が厳密に新しい場合のみ対象とする
    let Ok(dst_meta) = std::fs::metadata(dst) else { return false };
    let (Ok(src_mod), Ok(dst_mod)) = (src_meta.modified(), dst_meta.modified()) else {
        return false;
    };
    if src_mod <= dst_mod {
        return false;
    }

    // チェック2: サイズと内容が完全に同一なら上書き不要
    if src_meta.len() == dst_meta.len()
        && let (Ok(sb), Ok(db)) = (std::fs::read(src), std::fs::read(dst))
        && sb == db
    {
        return false;
    }

    // チェック3: 移行元が空でなく、JSONファイルなら構文が壊れていないこと
    if src_meta.len() == 0 {
        return false;
    }
    is_valid_source_file(src, &src_meta)
}

fn is_valid_source_file(src: &Path, _src_meta: &std::fs::Metadata) -> bool {
    let is_json = src.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json"));
    if is_json {
        let Ok(text) = std::fs::read_to_string(src) else { return false };
        return serde_json::from_str::<Value>(&text).is_ok();
    }
    true
}

/// 移行元ファイルを残したまま、一時ファイルへコピー→サイズ検証→リネームで安全に複製する
fn copy_file_safely(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let expected_len = std::fs::metadata(src).map_err(|e| e.to_string())?.len();
    let tmp_name = format!(".{}.migrating.tmp", dst.file_name().and_then(|n| n.to_str()).unwrap_or("file"));
    let tmp = dst.with_file_name(tmp_name);

    std::fs::copy(src, &tmp).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;

    let copied_len = std::fs::metadata(&tmp).map_err(|e| e.to_string())?.len();
    if copied_len != expected_len {
        let _ = std::fs::remove_file(&tmp);
        return Err("copied file size mismatch".to_string());
    }

    std::fs::rename(&tmp, dst).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}


fn read_json(name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(dir().join(name)).ok()?;
    serde_json::from_str(&text).ok()
}

/// 一時ファイルへ書いてから置き換える(書き込み中の終了で壊れないように)
fn write_json(name: &str, value: &impl serde::Serialize) -> Result<(), String> {
    let path = dir().join(name);
    let tmp = path.with_extension("tmp");
    let text = serde_json::to_string(value).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

pub fn load_config() -> Config {
    read_json("config.json")
        .and_then(|v| Config::from_saved(&v).ok())
        .unwrap_or_else(Config::default_config)
}

pub fn save_config(config: &Config) -> Result<(), String> {
    write_json("config.json", &config.to_value())
}

pub fn load_box() -> BoxFile {
    let mut file: BoxFile = read_json("box.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    file.reindex();
    file
}

pub fn save_box(file: &BoxFile) -> Result<(), String> {
    write_json("box.json", file)
}

pub fn load_evaluate_table() -> Option<EvaluateTable> {
    read_json("evaluate-table.json").and_then(|v| serde_json::from_value(v).ok())
}

pub fn save_evaluate_table(table: &EvaluateTable) -> Result<(), String> {
    write_json("evaluate-table.json", table)
}

/// 見た目の設定(本家にはない、このアプリ独自の設定)
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct UiSetting {
    /// None なら既定(游ゴシック等)
    pub font: Option<crate::fonts::FontChoice>,
    /// 表示倍率(文字の大きさ)
    pub zoom: f32,
    /// 配色(ライト・ダーク・OS に合わせる)
    pub theme: ThemeSetting,
    /// 「オール」とくい(ミュウ・ダークライ)の「とくい厳選」で使う項目
    pub all_specialty: AllSpecialtyMode,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ThemeSetting {
    #[default]
    Light,
    Dark,
    System,
}

impl ThemeSetting {
    pub fn is_dark(self, ctx: &eframe::egui::Context) -> bool {
        match self {
            ThemeSetting::Light => false,
            ThemeSetting::Dark => true,
            ThemeSetting::System => ctx.system_theme() == Some(eframe::egui::Theme::Dark),
        }
    }
}

impl Default for UiSetting {
    fn default() -> Self {
        UiSetting { font: None, zoom: 1.0, theme: ThemeSetting::Light, all_specialty: AllSpecialtyMode::Max }
    }
}

/// データ画面の料理の作成数(本家 localStorage `dataCookingNum`)
pub fn load_data_cooking_num() -> std::collections::HashMap<String, f64> {
    read_json("data-cooking-num.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn save_data_cooking_num(map: &std::collections::HashMap<String, f64>) -> Result<(), String> {
    // 0 は保存しない(本家と同じ)
    let nonzero: std::collections::BTreeMap<&String, &f64> = map.iter().filter(|(_, v)| **v != 0.0).collect();
    write_json("data-cooking-num.json", &nonzero)
}

/// 文字認識の設定(本家にはない、このアプリ独自の設定)
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct OcrSetting {
    pub engine: OcrEngineChoice,
    /// Google Cloud Vision の API キー(この PC の設定フォルダに平文で保存する)
    pub google_api_key: String,
    /// adb.exe の場所(空なら自動で探す)
    pub adb_path: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum OcrEngineChoice {
    #[default]
    Windows,
    Google,
}

pub fn load_ocr_setting() -> OcrSetting {
    read_json("ocr-setting.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn save_ocr_setting(setting: &OcrSetting) -> Result<(), String> {
    write_json("ocr-setting.json", setting)
}

/// 食材アイコンの見本(利用者が確定した食材)の保存先。ファイル名は「表示状態_時刻_食材名.png」
fn food_sample_dir() -> PathBuf {
    let dir = dir().join("food-samples");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 食材と表示状態(薄い/通常)ごとに残す見本の数。古いものから消す
const FOOD_SAMPLE_LIMIT: usize = 10;

pub fn load_food_samples() -> Vec<pokesle_ocr::food::FoodSample> {
    pokesle_ocr::food::load_food_samples(&food_sample_dir())
}

/// 全食材の通常表示の見本が揃っているか(ファイル名だけで調べる)
pub fn has_all_food_samples() -> bool {
    let Ok(entries) = std::fs::read_dir(food_sample_dir()) else { return false };
    let name_list: std::collections::HashSet<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let stem = name.strip_suffix(".png")?;
            let mut parts = stem.splitn(3, '_');
            (parts.next()? == "0").then_some(())?;
            parts.next()?;
            Some(parts.next()?.to_string())
        })
        .collect();
    pokesle_core::data::master().foods.iter().all(|food| name_list.contains(&food.name))
}

pub fn save_food_sample(sample: &pokesle_ocr::food::FoodSample) -> Result<(), String> {
    pokesle_ocr::food::save_food_sample(&food_sample_dir(), sample, FOOD_SAMPLE_LIMIT)
}

/// Google Cloud Vision の今月の利用回数
pub fn load_vision_usage() -> pokesle_ocr::google_vision::VisionUsage {
    read_json("vision-usage.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

#[allow(dead_code)] // 文字認識を実行する画面から使う
pub fn save_vision_usage(usage: &pokesle_ocr::google_vision::VisionUsage) -> Result<(), String> {
    write_json("vision-usage.json", usage)
}

pub fn load_ui_setting() -> UiSetting {
    read_json("ui-setting.json").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn save_ui_setting(setting: &UiSetting) -> Result<(), String> {
    write_json("ui-setting.json", setting)
}

const TEAM_SIM_CACHE_FILE: &str = "team-sim-cache.json";
const LAST_TEAM_RESULT_FILE: &str = "team-last-result.json";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTeamResult {
    pub result: pokesle_core::team_sim::TeamSimulationResult,
    pub config: pokesle_core::config::Config,
    pub completed_at: u64,
}

pub fn load_last_team_result() -> Option<SavedTeamResult> {
    read_json(LAST_TEAM_RESULT_FILE).and_then(|v| serde_json::from_value(v).ok())
}

pub fn save_last_team_result(saved: &SavedTeamResult) -> Result<(), String> {
    write_json(LAST_TEAM_RESULT_FILE, saved)
}

/// チームシミュレーションの永続キャッシュ（既存DBとは独立した使い捨てキャッシュファイル）
pub fn load_team_sim_cache() -> pokesle_core::sim_cache::TeamSimCache {
    let mut cache: pokesle_core::sim_cache::TeamSimCache =
        read_json(TEAM_SIM_CACHE_FILE).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
    cache.ensure_valid();
    cache
}

pub fn save_team_sim_cache(cache: &pokesle_core::sim_cache::TeamSimCache) -> Result<(), String> {
    write_json(TEAM_SIM_CACHE_FILE, cache)
}

pub fn clear_team_sim_cache() -> Result<(), String> {
    clear_team_sim_cache_in(&dir())
}

fn clear_team_sim_cache_in(dir: &Path) -> Result<(), String> {
    let path = dir.join(TEAM_SIM_CACHE_FILE);
    for target in [&path, &path.with_extension("tmp")] {
        match std::fs::remove_file(target) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let unique = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let path = std::env::temp_dir().join(format!("pokesle_storage_test_{name}_{}_{unique}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_with_mtime(path: &Path, content: &[u8], mtime: SystemTime) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(mtime).unwrap();
    }

    #[test]
    fn migrates_legacy_files_and_subdirectories_on_first_run() {
        let root = TempDir::new("first_run");
        let src = root.0.join("legacy");
        let dst = root.0.join("portable_data");
        std::fs::create_dir_all(src.join("food-samples")).unwrap();
        std::fs::write(src.join("config.json"), r#"{"version":1}"#).unwrap();
        std::fs::write(src.join("food-samples/0_123_りんご.png"), b"pngdata").unwrap();

        migrate_legacy_data(&src, &dst);

        assert!(dst.join(MIGRATED_MARKER).exists());
        assert_eq!(std::fs::read_to_string(dst.join("config.json")).unwrap(), r#"{"version":1}"#);
        assert_eq!(std::fs::read(dst.join("food-samples/0_123_りんご.png")).unwrap(), b"pngdata");
        // 移行元のファイルも消さずに残しておく
        assert!(src.join("config.json").exists());
        assert!(src.join("food-samples/0_123_りんご.png").exists());
    }

    #[test]
    fn keeps_newer_destination_and_overwrites_when_source_is_newer() {
        let root = TempDir::new("timestamps");
        let src = root.0.join("legacy");
        let dst = root.0.join("portable_data");
        let older = SystemTime::now() - Duration::from_secs(120);
        let newer = SystemTime::now() - Duration::from_secs(10);

        // config.json は移行先(dst)の方が新しい -> 移行先を維持
        write_with_mtime(&src.join("config.json"), br#"{"from":"legacy_old"}"#, older);
        write_with_mtime(&dst.join("config.json"), br#"{"from":"dst_new"}"#, newer);

        // box.json は移行元(src)の方が新しい -> 移行元で上書き
        write_with_mtime(&src.join("box.json"), br#"{"from":"legacy_new"}"#, newer);
        write_with_mtime(&dst.join("box.json"), br#"{"from":"dst_old"}"#, older);

        migrate_legacy_data(&src, &dst);

        assert_eq!(std::fs::read_to_string(dst.join("config.json")).unwrap(), r#"{"from":"dst_new"}"#);
        assert_eq!(std::fs::read_to_string(dst.join("box.json")).unwrap(), r#"{"from":"legacy_new"}"#);
    }

    #[test]
    fn does_not_overwrite_with_corrupt_or_empty_json_even_if_newer() {
        let root = TempDir::new("corrupt");
        let src = root.0.join("legacy");
        let dst = root.0.join("portable_data");
        let older = SystemTime::now() - Duration::from_secs(120);
        let newer = SystemTime::now() - Duration::from_secs(10);

        write_with_mtime(&dst.join("config.json"), br#"{"valid":true}"#, older);
        write_with_mtime(&src.join("config.json"), b"{broken json", newer);
        write_with_mtime(&dst.join("box.json"), br#"{"valid":true}"#, older);
        write_with_mtime(&src.join("box.json"), b"", newer);

        migrate_legacy_data(&src, &dst);

        assert_eq!(std::fs::read_to_string(dst.join("config.json")).unwrap(), r#"{"valid":true}"#);
        assert_eq!(std::fs::read_to_string(dst.join("box.json")).unwrap(), r#"{"valid":true}"#);
    }

    #[test]
    fn runs_only_once_after_marker_is_created() {
        let root = TempDir::new("once");
        let src = root.0.join("legacy");
        let dst = root.0.join("portable_data");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("config.json"), r#"{"first":true}"#).unwrap();

        migrate_legacy_data(&src, &dst);
        assert!(dst.join(MIGRATED_MARKER).exists());

        // 2回目以降は移行元にあっても移動しない
        std::fs::write(src.join("later.json"), r#"{"second":true}"#).unwrap();
        migrate_legacy_data(&src, &dst);

        assert!(!dst.join("later.json").exists());
        assert!(src.join("later.json").exists());
    }

    #[test]
    fn ignores_same_directory() {
        let root = TempDir::new("same_dir");
        let dir = root.0.join("data");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), r#"{"keep":true}"#).unwrap();

        migrate_legacy_data(&dir, &dir);

        assert_eq!(std::fs::read_to_string(dir.join("config.json")).unwrap(), r#"{"keep":true}"#);
    }

    #[test]
    fn clear_team_sim_cache_removes_file_and_ignores_missing() {
        let root = TempDir::new("clear_cache");
        let dir = root.0.join("data");
        std::fs::create_dir_all(&dir).unwrap();
        let cache_path = dir.join(TEAM_SIM_CACHE_FILE);
        let tmp_path = cache_path.with_extension("tmp");
        std::fs::write(&cache_path, "{}").unwrap();
        std::fs::write(&tmp_path, "{}").unwrap();

        clear_team_sim_cache_in(&dir).unwrap();
        assert!(!cache_path.exists());
        assert!(!tmp_path.exists());

        // ファイルが存在しない状態でもエラーにならない
        clear_team_sim_cache_in(&dir).unwrap();
    }
}
