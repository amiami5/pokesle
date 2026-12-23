//! 設定。
//!
//! 初期値は本家の `src/data/default-config.ts` を書き出した `data/default-config.json`。
//! 保存済み設定は本家の `mergeObject` と同じく「初期値に存在するキーだけを上書き、配列は丸ごと置換」で
//! マージしてから型付きの構造体へ変換する。計算で参照しない項目は `extra` にそのまま保持する。

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

static DEFAULT_CONFIG_JSON: &str = include_str!("../data/default-config.json");

/// 初期設定の中の workerNum(スレッド数)をすべて置き換える
fn set_worker_num(value: &mut Value, n: f64) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "workerNum" && v.is_number() {
                    *v = Value::from(n);
                } else {
                    set_worker_num(v, n);
                }
            }
        }
        Value::Array(list) => list.iter_mut().for_each(|v| set_worker_num(v, n)),
        _ => {}
    }
}

/// 本家の初期設定(JSON) + 本アプリ独自の永続設定キー
pub fn default_config_value() -> Value {
    let mut value: Value = serde_json::from_str(DEFAULT_CONFIG_JSON).expect("default-config.json の読み込みに失敗しました");
    // 本家は固定値(4)だが、このアプリでは実行する PC の論理CPU数を初期値にする
    if let Ok(n) = std::thread::available_parallelism() {
        set_worker_num(&mut value, n.get().min(64) as f64);
    }
    // merge_object は base に存在するキーのみ残すため、独自拡張キーの初期値をここで補う
    if let Some(sim) = value.get_mut("simulation").and_then(|v| v.as_object_mut()) {
        sim.entry("fixIncludeCurrent").or_insert(Value::Bool(false));
    }
    if let Some(ts) = value.get_mut("teamSimulation").and_then(|v| v.as_object_mut()) {
        ts.entry("sortByEnergy").or_insert(Value::Bool(false));
        if let Some(req) = ts.get_mut("require").and_then(|v| v.as_object_mut()) {
            req.entry("healer").or_insert(Value::Bool(false));
        }
        if let Some(res) = ts.get_mut("result").and_then(|v| v.as_object_mut()) {
            res.entry("sortByEnergy").or_insert(Value::Bool(false));
        }
    }
    if let Some(pl) = value.get_mut("pokemonList").and_then(|v| v.as_object_mut()) {
        pl.entry("candyBoostIncludeNormal").or_insert(Value::Bool(false));
    }
    value
}

/// 本家の `mergeObject`。`base` に存在するキーだけを `overlay` で上書きする。
pub fn merge_object(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            for (key, value) in b.iter_mut() {
                if let Some(ov) = o.get(key) {
                    merge_object(value, ov);
                }
            }
        }
        (Value::Object(_), _) => {}
        (b, o) => *b = o.clone(),
    }
}

/// JS の真偽判定(null/0/""/false が偽)で bool に変換する
pub fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn de_truthy<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(js_truthy(&Value::deserialize(d)?))
}

/// 数値・真偽値・null を数値にする(true=1, false/null=0)
fn de_js_num<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Bool(b) => b as i32 as f64,
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    })
}

/// 数値または null(空文字も null 扱い)
fn de_opt_num<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) if !s.is_empty() => s.parse().ok(),
        Value::Bool(b) => Some(b as i32 as f64),
        _ => None,
    })
}

fn default_one() -> f64 {
    1.0
}

fn default_fourteen() -> f64 {
    14.0
}

/// 「オール」とくい(ミュウ・ダークライ)の「とくい厳選」の扱い
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AllSpecialtyMode {
    /// きのみ・食材・スキルのうち最も高い値
    #[default]
    Max,
    Berry,
    Food,
    Skill,
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default)]
    pub v: f64,
    pub sleep_time: f64,
    pub check_freq: f64,
    pub version: VersionConfig,
    pub simulation: SimulationConfig,
    pub team_simulation: TeamSimulationConfig,
    #[serde(default)]
    pub food_default_num: HashMap<String, f64>,
    #[serde(default, deserialize_with = "de_truthy")]
    pub food_unlimited: bool,
    pub select_evaluate: EvaluateConfig,
    pub tmp_evaluate: EvaluateConfig,
    pub candy: CandyConfig,
    pub food_stock: FoodStockConfig,
    pub worker_num: f64,
    pub summary: SummaryConfig,
    /// 実行時にだけ指定される: 純粋なミントでの評価も行う
    #[serde(default, deserialize_with = "de_truthy", skip_serializing_if = "std::ops::Not::not")]
    pub pure_mint: bool,
    /// 実行時にだけ指定される: ミント後のせいかく(None なら「まじめ」)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pure_mint_nature: Option<String>,
    /// 実行時にだけ指定される: ボックス整理モード
    #[serde(default, deserialize_with = "de_truthy", skip_serializing_if = "std::ops::Not::not")]
    pub cleaning: bool,
    /// 実行時にだけ指定される: かいほうポケモン(ミュウ・ダークライ)もオンデマンドで厳選評価する
    #[serde(default, deserialize_with = "de_truthy", skip_serializing_if = "std::ops::Not::not")]
    pub kaihou_evaluate: bool,
    /// 実行時にだけ指定される: オールとくいの「とくい厳選」の扱い
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_specialty: Option<AllSpecialtyMode>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// 食材準備(本家 `config.foodStock`)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoodStockConfig {
    /// 料理の種類名 → 重み(%)
    #[serde(default)]
    pub weight: BTreeMap<String, f64>,
    #[serde(default, deserialize_with = "de_js_num")]
    pub bag_size: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub cooking_num: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub candidate_num: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub min_food_num: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub max_food_num: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub surplus_food_num: f64,
    #[serde(default, deserialize_with = "de_truthy")]
    pub exclude_max_recipe_lv: bool,
}

impl FoodStockConfig {
    pub fn weight_of(&self, t: crate::data::CookingType) -> f64 {
        self.weight.get(t.name()).copied().unwrap_or(0.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionConfig {
    pub history: Value,
    pub evaluate_table: Option<Value>,
    pub evaluate_table_sleep_time: f64,
    pub evaluate_table_check_freq: f64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventBonusTarget {
    #[serde(default)]
    pub types: HashMap<String, bool>,
    #[serde(default)]
    pub specialties: HashMap<String, bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventBonus {
    pub target: EventBonusTarget,
    pub berry: f64,
    pub food: f64,
    pub skill_rate: f64,
    pub skill_lv: f64,
    pub bag: f64,
    pub bag_rate: f64,
}

impl Default for EventBonus {
    /// 本家の `createEventBonus()`
    fn default() -> Self {
        let m = crate::data::master();
        EventBonus {
            target: EventBonusTarget {
                types: m.berries.iter().map(|b| (b.type_name.clone(), false)).collect(),
                specialties: ["きのみ", "食材", "スキル"].iter().map(|s| (s.to_string(), false)).collect(),
            },
            berry: 0.0,
            food: 0.0,
            skill_rate: 1.0,
            skill_lv: 0.0,
            bag: 0.0,
            bag_rate: 1.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillEventBonus {
    pub berry_burst: f64,
    pub food_get: f64,
    #[serde(default = "default_one")]
    pub shard: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResearchEventBonus {
    #[serde(default = "default_one")]
    pub shard: f64,
}

impl Default for ResearchEventBonus {
    fn default() -> Self {
        Self { shard: 1.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldSetting {
    #[serde(default)]
    pub bonus: f64,
    #[serde(default = "default_shard_efficiency")]
    pub shard_efficiency: f64,
}

fn default_shard_efficiency() -> f64 {
    12000.0
}

impl Default for FieldSetting {
    fn default() -> Self {
        Self { bonus: 0.0, shard_efficiency: 12000.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PotEventBonus {
    #[serde(default)]
    pub add: f64,
    #[serde(default = "default_one")]
    pub rate: f64,
}

impl Default for PotEventBonus {
    fn default() -> Self {
        Self { add: 0.0, rate: 1.0 }
    }
}

impl PotEventBonus {
    /// 鍋サイズにイベントボーナスの倍率・追加、スキル拡張、いいキャンプチケットを適用する
    pub fn apply(&self, base_pot: f64, skill_add: f64, camp_ticket: bool) -> f64 {
        crate::js::round((base_pot * self.rate + self.add + skill_add) * if camp_ticket { 1.5 } else { 1.0 })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventBonusGlobal {
    pub skill: SkillEventBonus,
    #[serde(default)]
    pub research: ResearchEventBonus,
    #[serde(default)]
    pub food: Option<String>,
    #[serde(default)]
    pub pot: PotEventBonus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CookingSetting {
    #[serde(default)]
    pub lv: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterCondition {
    #[serde(rename = "type", default)]
    pub condition_type: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default, deserialize_with = "de_truthy")]
    pub mode: bool,
    #[serde(default, deserialize_with = "de_truthy")]
    pub disabled: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterConfig {
    #[serde(default, deserialize_with = "de_truthy")]
    pub enable: bool,
    #[serde(default)]
    pub condition_list: Vec<FilterCondition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulationConfig {
    pub select_type: f64,
    pub select_border: f64,
    pub field: String,
    pub field_ex: f64,
    #[serde(default)]
    pub field_settings: HashMap<String, FieldSetting>,
    pub berry_list: Vec<String>,
    pub berry_energy_rate: HashMap<String, f64>,
    /// 空文字は「全カテゴリ」
    #[serde(default)]
    pub cooking_type: Option<String>,
    pub cooking_weight: f64,
    pub shard_weight: f64,
    #[serde(deserialize_with = "de_truthy")]
    pub camp_ticket: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub genki_full: bool,
    pub event_bonus_list: Vec<EventBonus>,
    pub event_bonus: EventBonusGlobal,
    pub pot_size: f64,
    #[serde(deserialize_with = "de_truthy")]
    pub bag_over_operation: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub research_rank_max: bool,

    #[serde(deserialize_with = "de_truthy")]
    pub fix: bool,
    #[serde(deserialize_with = "de_opt_num")]
    pub fix_lv: Option<f64>,
    #[serde(deserialize_with = "de_truthy")]
    pub fix_evolve: bool,
    /// サマリーきのみ集計用: 進化仮定時に進化前・中間進化も候補に含めて比較する
    #[serde(skip)]
    pub fix_evolve_all_stages: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub fix_evolve_exclude_sleep: bool,
    pub fix_resource_mode: f64,
    #[serde(deserialize_with = "de_truthy")]
    pub fix_sub_skill_seed: bool,
    /// false/0: なし、1: 厳選設定のスキルレベル、2: 最大
    #[serde(deserialize_with = "de_js_num")]
    pub fix_skill_seed: f64,
    #[serde(default, deserialize_with = "de_truthy")]
    pub fix_sleep_ribbon: bool,
    /// 育成仮定ON時、育成前の状態(現時点の上位候補)もチーム候補に残す
    #[serde(default, deserialize_with = "de_truthy")]
    pub fix_include_current: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub fix_check_list: bool,
    #[serde(deserialize_with = "de_opt_num")]
    pub fix_border: Option<f64>,
    #[serde(deserialize_with = "de_opt_num")]
    pub fix_border_specialty: Option<f64>,
    pub fix_filter: FilterConfig,

    pub enable_cooking: HashMap<String, bool>,
    pub cooking_settings: HashMap<String, CookingSetting>,
    #[serde(deserialize_with = "de_truthy")]
    pub cooking_recipe_lv_type1: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub cooking_recipe_lv_type2: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub cooking_recipe_lv_type3: bool,
    #[serde(deserialize_with = "de_truthy")]
    pub cooking_recipe_lv_type4: bool,
    pub cooking_recipe_fix_lv: f64,
    pub cooking_recipe_repeat_lv: f64,
    pub cooking_recipe_repeat_lv2: f64,
    pub remain_food_mode: f64,
    pub remain_food_rate: f64,
    pub mode: f64,
    pub filter: FilterConfig,
    pub expect_type: HashMap<String, f64>,
    pub skill_rate: HashMap<String, f64>,

    // 以下は実行時にだけ指定される
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub berry_energy_weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub food_energy_weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub skill_energy_ignore: Option<f64>,
    #[serde(default, deserialize_with = "de_truthy", skip_serializing_if = "std::ops::Not::not")]
    pub sunday_prepare: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub help_bonus: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub shard_to_energy: Option<f64>,

    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SimulationConfig {
    /// 料理カテゴリ(空文字・未指定は None)
    pub fn cooking_type(&self) -> Option<crate::data::CookingType> {
        self.cooking_type.as_deref().and_then(crate::data::CookingType::from_name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamRequire {
    pub day_help_rate: f64,
    pub night_help_rate: f64,
    pub suimin_exp: f64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub healer: bool,
    pub specialty_num: HashMap<String, f64>,
    pub type_num: HashMap<String, f64>,
}

/// チームシミュレーションのスコア配点(本家 `teamSimulation.scoreWeights`)
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamScoreWeights {
    pub energy: f64,
    pub cooking: f64,
    pub shard: f64,
    pub candy: f64,
}

impl Default for TeamScoreWeights {
    fn default() -> Self {
        Self { energy: 1.0, cooking: 1.0, shard: 0.2, candy: 200.0 }
    }
}

fn default_search_mode() -> String {
    "auto".to_string()
}

fn default_search_precision() -> String {
    "standard".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamSimulationConfig {
    #[serde(default)]
    pub daily_energy: f64,
    #[serde(default)]
    pub score_weights: TeamScoreWeights,
    #[serde(default = "default_search_mode")]
    pub search_mode: String,
    #[serde(default = "default_search_precision")]
    pub search_precision: String,
    #[serde(default = "default_true")]
    pub refine_cooking: bool,
    pub max_rank_berry: f64,
    pub max_rank_food: f64,
    pub max_rank_not_support: f64,
    pub max_rank_all: f64,
    pub result_num: f64,
    pub cooking_num: f64,
    pub night_cap_pikachu: f64,
    pub food_get_evaluate_type: f64,
    pub food_get_evaluate_rate: f64,
    pub require: TeamRequire,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sort_by_energy: bool,

    // 以下は実行時にだけ指定される
    /// 曜日(0:月曜～6:日曜)。None は1週間
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub day: Option<f64>,
    /// 指定曜日から日曜終了までの残り期間を通しで計算するか(false は従来どおり1日のみ)
    #[serde(default, deserialize_with = "de_truthy", skip_serializing_if = "std::ops::Not::not")]
    pub until_sunday: bool,
    /// 週末まで通し計算時の日数(時間/24)
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub day_length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub time_length: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub initial_cooking_change: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub initial_cooking_power_up: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub before_energy: Option<f64>,

    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecialtyEvaluateConfig {
    pub berry_energy_rate: f64,
    pub food_energy_rate: f64,
    pub food_get_rate: f64,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub skill_lv_type: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PokemonTarget {
    #[serde(rename = "type", default)]
    pub target_type: Option<String>,
    #[serde(default, deserialize_with = "de_truthy")]
    pub all: bool,
    #[serde(default)]
    pub specialties: BTreeMap<String, bool>,
    #[serde(default)]
    pub skill_name_list: Vec<String>,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub friend_point: Option<f64>,
    #[serde(default)]
    pub pokemon_name_list: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateRuleSetting {
    #[serde(rename = "type")]
    pub setting_type: String,
    #[serde(default)]
    pub skill_name: Option<String>,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub value: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub skill_lv_type: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub skill_lv: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateRule {
    pub target: PokemonTarget,
    #[serde(default)]
    pub setting_list: Vec<EvaluateRuleSetting>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddRate {
    pub add: f64,
    pub rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubSkillEvaluate {
    pub suimin_exp_bonus: AddRate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NatureEvaluate {
    pub exp_up: AddRate,
    pub exp_down: AddRate,
}

/// 厳選評価の設定(`selectEvaluate` / `tmpEvaluate`)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateConfig {
    pub shard_energy_rate: f64,
    pub shard_energy: f64,
    pub shard_bonus: f64,
    pub silver_seed: HashMap<String, bool>,
    pub help_bonus: f64,
    pub team_help_bonus: f64,
    #[serde(default = "default_fourteen")]
    pub team_help_bonus_base: f64,
    #[serde(default = "default_one")]
    pub team_help_bonus_without_self: f64,
    pub support_border: f64,
    pub support_rank_num: f64,
    pub cooking_power_up_type: f64,
    pub cooking_power_up_rate: f64,
    pub healer: f64,
    pub expect_type: HashMap<String, f64>,
    #[serde(deserialize_with = "de_truthy")]
    pub genki_full_if_self_heal: bool,
    pub level_list: BTreeMap<u32, bool>,
    pub specialty: HashMap<String, SpecialtyEvaluateConfig>,
    #[serde(default)]
    pub max_skill_lv_skill_name_list: Vec<String>,
    #[serde(default)]
    pub rule_list: Vec<EvaluateRule>,
    pub sub_skill: SubSkillEvaluate,
    pub nature: NatureEvaluate,
    pub skill_energy: HashMap<String, Vec<Option<f64>>>,
    pub pokemon_sleep_time: f64,
    pub energy_per_candy: f64,

    // tmpEvaluate のみ
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub sleep_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub check_freq: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub worker_num: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub score_for_healer_evaluate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "de_opt_num")]
    pub score_for_support_evaluate: Option<f64>,

    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl EvaluateConfig {
    /// 有効なレベル(昇順)
    pub fn enabled_levels(&self) -> Vec<u32> {
        self.level_list.iter().filter(|(_, e)| **e).map(|(lv, _)| *lv).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandyConfig {
    #[serde(deserialize_with = "de_opt_num")]
    pub shard: Option<f64>,
    pub boost_multiply: f64,
    pub boost_shard: f64,
    /// s/m/l(アメS/M/L) と、各ポケモンのアメ名
    pub bag: HashMap<String, f64>,
}

impl CandyConfig {
    /// アメS/M/L を個別アメ換算した数
    pub fn free_candy(&self) -> f64 {
        let g = |k: &str| self.bag.get(k).copied().unwrap_or(0.0);
        g("s") * 3.0 + g("m") * 20.0 + g("l") * 100.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryConfig {
    pub checklist: ChecklistConfig,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn de_truthy_map<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, bool>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), js_truthy(v))).collect(),
        _ => BTreeMap::new(),
    })
}

fn default_true() -> bool {
    true
}

/// チェックリストの設定(`summary.checklist`)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecklistConfig {
    #[serde(default = "default_true", deserialize_with = "de_truthy")]
    pub show_mint: bool,
    pub pokemon_condition: PokemonConditionConfig,
    pub food: FoodChecklistConfig,
    pub skill: SkillChecklistConfig,
    pub field: FieldChecklistConfig,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PokemonConditionConfig {
    #[serde(default)]
    pub list: Vec<PokemonCondition>,
    /// 基準レベル(数値 または "max")
    #[serde(default)]
    pub select_lv: Value,
    #[serde(default, deserialize_with = "de_truthy_map")]
    pub disable_pokemon_map: BTreeMap<String, bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// チェックリストのポケモン厳選基準レベル
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectLvMode {
    Lv(u32),
    Max,
    Average,
    GeometricMean,
}

impl PokemonConditionConfig {
    /// 基準レベル("max" / "average" / "geometricMean" / 正の整数)
    pub fn select_lv_mode(&self) -> Option<SelectLvMode> {
        let n = match &self.select_lv {
            Value::String(s) if s == "max" => return Some(SelectLvMode::Max),
            Value::String(s) if s == "average" => return Some(SelectLvMode::Average),
            Value::String(s) if s == "geometricMean" => return Some(SelectLvMode::GeometricMean),
            Value::String(s) => s.parse::<f64>().ok()?,
            Value::Number(n) => n.as_f64()?,
            _ => return None,
        };
        (n >= 0.0 && n.fract() == 0.0).then_some(SelectLvMode::Lv(n as u32))
    }

    /// 基準レベル。数値でも "max" でもなければ None(本家では該当なしになる)
    pub fn select_lv(&self) -> Option<crate::evaluate_table::EvalLv> {
        use crate::evaluate_table::EvalLv;
        match self.select_lv_mode()? {
            SelectLvMode::Lv(lv) => Some(EvalLv::Lv(lv)),
            SelectLvMode::Max => Some(EvalLv::Max),
            SelectLvMode::Average | SelectLvMode::GeometricMean => None,
        }
    }
}

/// ポケモン別の厳選条件1件
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PokemonCondition {
    #[serde(default)]
    pub target: Option<PokemonTarget>,
    #[serde(default, deserialize_with = "de_truthy")]
    pub aaa: bool,
    #[serde(default, deserialize_with = "de_truthy")]
    pub aab: bool,
    #[serde(default, deserialize_with = "de_truthy")]
    pub aac: bool,
    #[serde(default, deserialize_with = "de_truthy")]
    pub aba: bool,
    #[serde(default, deserialize_with = "de_truthy")]
    pub abb: bool,
    #[serde(default, deserialize_with = "de_truthy")]
    pub abc: bool,
    /// 総合厳選度(%)
    #[serde(default, deserialize_with = "de_opt_num")]
    pub energy_border: Option<f64>,
    /// とくい厳選度(%)
    #[serde(default, deserialize_with = "de_opt_num")]
    pub specialty_border: Option<f64>,
    /// 食材/スキル基準を満たしたら厳選済みとする
    #[serde(default, deserialize_with = "de_truthy")]
    pub also_food_and_skill: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl PokemonCondition {
    /// 食材構成の名前と有効フラグ(AAA～ABC の順)
    pub fn food_flags(&self) -> [(&'static str, bool); 6] {
        [("AAA", self.aaa), ("AAB", self.aab), ("AAC", self.aac), ("ABA", self.aba), ("ABB", self.abb), ("ABC", self.abc)]
    }

    pub fn food_flags_mut(&mut self) -> [(&'static str, &mut bool); 6] {
        [
            ("AAA", &mut self.aaa),
            ("AAB", &mut self.aab),
            ("AAC", &mut self.aac),
            ("ABA", &mut self.aba),
            ("ABB", &mut self.abb),
            ("ABC", &mut self.abc),
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoodChecklistConfig {
    #[serde(default, deserialize_with = "de_truthy_map")]
    pub enable_map: BTreeMap<String, bool>,
    /// 0: ポケモンの能力に対しての割合、1: 必要最大数に対しての割合
    #[serde(default, deserialize_with = "de_js_num")]
    pub border_type: f64,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub border_lv: Option<f64>,
    /// 厳選度(%)。null は理論値(100)
    #[serde(default, deserialize_with = "de_opt_num")]
    pub border_rate: Option<f64>,
    #[serde(default, deserialize_with = "de_js_num")]
    pub border_value: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub target_value: f64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillChecklistConfig {
    #[serde(default, deserialize_with = "de_truthy_map")]
    pub enable_map: BTreeMap<String, bool>,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub border_lv: Option<f64>,
    #[serde(default, deserialize_with = "de_opt_num")]
    pub border_rate: Option<f64>,
    #[serde(default, deserialize_with = "de_js_num")]
    pub border_value: f64,
    #[serde(default, deserialize_with = "de_js_num")]
    pub target_value: f64,
    #[serde(default, deserialize_with = "de_truthy")]
    pub skill_specialty_only: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldChecklistConfig {
    /// ミント使用後がチェックリストに該当した場合、フィールド別からも除外
    #[serde(default, deserialize_with = "de_truthy")]
    pub exclude_mint: bool,
    /// フィールド別画面に進化後を表示
    #[serde(default, deserialize_with = "de_truthy")]
    pub shinkago: bool,
    /// バケッチャ・パンプジンをまとめて表示
    #[serde(default, deserialize_with = "de_truthy")]
    pub bakeccha_matome: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ChecklistConfig {
    /// 本家 check-list.vue 冒頭の基準レベル補正(未設定・無効なら Lv60 以上の最小、なければ最大)
    pub fn normalize_border_lv(&mut self, lv_list: &[u32]) -> bool {
        let pick = lv_list.iter().copied().find(|&x| x >= 60).or(lv_list.last().copied()).map(|x| x as f64);
        let mut changed = false;
        for border_lv in [&mut self.food.border_lv, &mut self.skill.border_lv] {
            if !border_lv.is_some_and(|x| lv_list.iter().any(|&l| l as f64 == x)) {
                changed |= *border_lv != pick;
                *border_lv = pick;
            }
        }
        changed
    }
}

impl SimulationConfig {
    /// 選択中フィールドの設定を返す（本家 `getFieldSetting`）
    pub fn field_setting(&self) -> FieldSetting {
        self.field_settings.get(&self.field).cloned().unwrap_or_else(|| FieldSetting {
            bonus: 0.0,
            shard_efficiency: if crate::data::master().field(&self.field).is_some_and(|f| f.ex) {
                10000.0
            } else {
                12000.0
            },
        })
    }

    /// 選択中フィールドの設定への可変参照を返す
    pub fn field_setting_mut(&mut self) -> &mut FieldSetting {
        let field = self.field.clone();
        self.field_settings.entry(field.clone()).or_insert_with(|| FieldSetting {
            bonus: 0.0,
            shard_efficiency: if crate::data::master().field(&field).is_some_and(|f| f.ex) {
                10000.0
            } else {
                12000.0
            },
        })
    }

    /// 選択中フィールドのフィールドボーナス(%)を返す
    pub fn field_bonus(&self) -> f64 {
        self.field_setting().bonus
    }
}

/// スレッド数の上限(画面の入力欄の最大値に合わせる)
const MAX_THREAD_NUM: f64 = 100.0;

impl Config {
    /// 本家の初期設定
    pub fn default_config() -> Config {
        Config::from_value(&default_config_value()).expect("初期設定の変換に失敗しました")
    }

    /// 保存済み設定を初期設定へマージして読み込む
    pub fn from_saved(saved: &Value) -> Result<Config, String> {
        // 旧形式の設定は読み込み前に現在の形式へ直す(本家 config.ts と同じ)
        let mut saved = saved.clone();
        crate::config_migrate::migrate_saved(&mut saved);
        let mut base = default_config_value();
        let current_v = base.get("v").cloned();
        merge_object(&mut base, &saved);
        // マイグレーション済みの設定が古い v のまま保存され、次回起動時に再マイグレーションされるのを防ぐ
        if let Some(v) = current_v {
            base["v"] = v;
        }
        Self::from_value(&base)
    }

    /// 1エナジーあたりのリサーチゆめのかけら獲得量（本家 `getResearchShardRate`）
    pub fn research_shard_rate(&self) -> f64 {
        let sleep_score = (self.sleep_time / 8.5).clamp(0.0, 1.0) * 100.0;
        sleep_score / self.simulation.field_setting().shard_efficiency
    }

    /// 1ゆめのかけらあたりのエナジー換算値（本家 `getResearchShardToEnergy`）
    pub fn research_shard_to_energy(&self, day_rate: f64) -> f64 {
        let rate = self.research_shard_rate();
        if rate > 0.0 { 1.0 / rate / day_rate } else { 0.0 }
    }

    pub fn from_value(value: &Value) -> Result<Config, String> {
        serde_json::from_value(value.clone()).map_err(|e| e.to_string())
    }

    /// 計算に使うスレッド数(取り込んだ設定の異常な値でメモリを使い果たさないよう上限をかける)
    pub fn thread_num(&self) -> usize {
        self.worker_num.max(1.0).min(MAX_THREAD_NUM) as usize
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("設定のシリアライズに失敗しました")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrip() {
        let config = Config::default_config();
        assert_eq!(config.sleep_time, 8.5);
        assert_eq!(config.select_evaluate.enabled_levels(), vec![30, 50, 60, 70]);
        let v = config.to_value();
        let back = Config::from_value(&v).unwrap();
        assert_eq!(back.check_freq, config.check_freq);
    }

    #[test]
    fn merge_keeps_only_default_keys() {
        let mut base = serde_json::json!({ "a": 1, "b": { "c": [1, 2], "d": 3 } });
        merge_object(&mut base, &serde_json::json!({ "a": 2, "x": 9, "b": { "c": [5], "e": 1 } }));
        assert_eq!(base, serde_json::json!({ "a": 2, "b": { "c": [5], "d": 3 } }));
    }

    #[test]
    fn pot_event_bonus_apply_and_default() {
        let def = PotEventBonus::default();
        assert_eq!(def.add, 0.0);
        assert_eq!(def.rate, 1.0);
        assert_eq!(def.apply(87.0, 0.0, false), 87.0);
        assert_eq!(def.apply(87.0, 10.0, true), 146.0);

        let event_pot = PotEventBonus { add: 5.0, rate: 1.5 };
        // 87 * 1.5 + 5 + 10 = 145.5 -> round = 146
        assert_eq!(event_pot.apply(87.0, 10.0, false), 146.0);
        // (87 * 1.5 + 5 + 0) * 1.5 = 203.25 -> round = 203
        assert_eq!(event_pot.apply(87.0, 0.0, true), 203.0);

        // 旧保存データ(potキーなし)でもデフォルト値で読み込めること
        let saved = serde_json::json!({
            "simulation": {
                "eventBonus": {
                    "skill": { "berryBurst": 1.5, "foodGet": 1.0 },
                    "food": null
                }
            }
        });
        let cfg = Config::from_saved(&saved).unwrap();
        assert_eq!(cfg.simulation.event_bonus.pot.add, 0.0);
        assert_eq!(cfg.simulation.event_bonus.pot.rate, 1.0);
    }

    #[test]
    fn field_settings_migrate_from_legacy_field_bonus() {
        let saved = serde_json::json!({
            "simulation": {
                "field": "シアンの砂浜",
                "fieldBonus": 75,
                "fieldBonusMap": {
                    "ワカクサ本島": 85,
                    "シアンの砂浜": 75
                }
            }
        });
        let cfg = Config::from_saved(&saved).unwrap();
        assert_eq!(cfg.simulation.field, "シアンの砂浜");
        assert_eq!(cfg.simulation.field_bonus(), 75.0);
        assert_eq!(cfg.simulation.field_settings.get("ワカクサ本島").map(|s| s.bonus), Some(85.0));
        assert_eq!(cfg.simulation.field_settings.get("ワカクサ本島").map(|s| s.shard_efficiency), Some(12000.0));
        assert_eq!(cfg.simulation.field_settings.get("ワカクサ本島EX").map(|s| s.shard_efficiency), Some(10000.0));
        assert_eq!(cfg.simulation.field_settings.get("シアンの砂浜").map(|s| s.bonus), Some(75.0));
    }

    #[test]
    fn field_bonus_persists_across_save_and_reload_from_legacy_version() {
        let saved = serde_json::json!({
            "v": 20260928,
            "simulation": {
                "field": "ワカクサ本島",
                "fieldBonus": 50
            }
        });
        let mut cfg = Config::from_saved(&saved).unwrap();
        cfg.simulation.field_setting_mut().bonus = 75.0;
        let dumped = cfg.to_value();
        let reloaded = Config::from_saved(&dumped).unwrap();
        assert_eq!(reloaded.simulation.field_bonus(), 75.0);
    }

    #[test]
    fn custom_team_require_and_extension_keys_persist_across_reload() {
        let mut cfg = Config::default_config();
        cfg.team_simulation.require.healer = true;
        cfg.team_simulation.require.day_help_rate = 120.0;
        cfg.team_simulation.require.specialty_num.insert("スキル".into(), 1.0);
        cfg.team_simulation.require.type_num.insert("でんき".into(), 1.0);
        cfg.team_simulation.sort_by_energy = true;
        cfg.simulation.fix_include_current = true;

        let dumped = cfg.to_value();
        let reloaded = Config::from_saved(&dumped).unwrap();
        assert!(reloaded.team_simulation.require.healer);
        assert_eq!(reloaded.team_simulation.require.day_help_rate, 120.0);
        assert_eq!(reloaded.team_simulation.require.specialty_num.get("スキル").copied(), Some(1.0));
        assert_eq!(reloaded.team_simulation.require.type_num.get("でんき").copied(), Some(1.0));
        assert!(reloaded.team_simulation.sort_by_energy);
        assert!(reloaded.simulation.fix_include_current);
    }
}
