//! ボックス画面: 一覧・追加/編集・TSV取り込み/書き出し・概算

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use eframe::egui;
use egui_extras::{Column, TableBuilder};
use pokesle_core::box_io::{self, TsvColumns};
use pokesle_core::box_sim::BoxResult;
use pokesle_core::check_list::CheckHit;
use pokesle_core::data::{master, Pokemon};
use pokesle_core::evaluate_table::EvalLv;
use pokesle_core::exp::{calc_require_info, RequireInfo};
use pokesle_core::js::to_fixed;
use pokesle_core::sim_pokemon::{BoxPokemon, SimPokemon};
use pokesle_core::team_sim::simulate_box;
use serde::{Deserialize, Serialize};

use super::evaluate_detail::EvaluateDetail;
use super::pokemon_edit::{EditResult, PokemonEdit};
use super::{common_setting, fmt_fixed, fmt_num, food_icon, kana_sort_key, nature_label, short_pokemon_name, style};
use crate::app::Shared;
use crate::job::Job;

/// サブスキルの解放レベル(本家 pokemon-simulator.ts)
const SUB_SKILL_LV: [u32; 5] = [10, 25, 50, 70, 80];

/// 数値の表示形式(本家 sortable-table.vue)
#[derive(Clone, Copy)]
enum Fmt {
    /// 小数点以下の桁数
    Num(usize),
    /// ×100 して % 表示(小数点以下の桁数)
    Percent(usize),
}

/// 「シミュ詳細」の列(本家 index.vue の `config.pokemonList.simulatedInfo`)
const DETAIL_COLUMNS: [(&str, &str, Fmt, fn(&SimPokemon) -> f64); 26] = [
    ("speed", "おてつだい\n時間", Fmt::Num(0), |p| p.speed),
    ("dayHelpNum", "日中おてつ\nだい回数", Fmt::Num(2), |p| p.day_help_num),
    ("nightHelpNum", "夜間おてつ\nだい回数", Fmt::Num(2), |p| p.night_help_num),
    ("berryNum", "きのみ\n個数", Fmt::Num(0), |p| p.berry_num),
    ("bEpH", "きのみ\n/手伝い", Fmt::Num(1), |p| p.b_ep_h),
    ("bEpD", "きのみ\n/日", Fmt::Num(1), |p| p.b_ep_d),
    ("foodRate", "食材\n率", Fmt::Percent(1), |p| p.food_rate),
    ("foodNum", "食材\n個数", Fmt::Num(1), |p| p.food_num),
    ("fEpH", "食材エナジー\n/手伝い", Fmt::Num(1), |p| p.f_ep_h),
    ("foodHelpNumPerDay", "食材回数\n/日", Fmt::Num(2), |p| p.f_ep_d / p.f_ep_h),
    ("fEpD", "食材\n/日", Fmt::Num(1), |p| p.f_ep_d),
    ("pickupEnergyPerHelp", "きのみ+食材\n/手伝い", Fmt::Num(1), |p| p.pickup_energy_per_help),
    ("pickupEnergyPerDay", "きのみ+食材\n/日", Fmt::Num(1), |p| p.pickup_energy_per_day),
    ("bag", "所持\n数", Fmt::Num(0), |p| p.bag),
    ("bagFullHelpNum", "いつ育\n到達回数", Fmt::Num(1), |p| p.bag_full_help_num),
    ("normalHelpNum", "通常おてつ\nだい回数", Fmt::Num(2), |p| p.normal_help_num),
    ("berryHelpNum", "いつ育おてつ\nだい回数", Fmt::Num(2), |p| p.berry_help_num),
    ("fixedSkillLv", "補正後\nスキルLv", Fmt::Num(0), |p| p.fixed_skill_lv),
    ("skillRate", "スキル確率", Fmt::Percent(2), |p| p.skill_rate),
    ("ceilSkillRate", "天井補正\nスキル確率", Fmt::Percent(2), |p| p.ceil_skill_rate),
    ("skillPerDay", "スキル\n回数/日", Fmt::Num(2), |p| p.skill_per_day),
    ("skillEnergyPerDay", "スキル\nエナジー/日", Fmt::Num(1), |p| p.skill_energy_per_day),
    ("shard", "スキル\nゆめかけ/日", Fmt::Num(1), |p| p.shard),
    ("energyPerDay", "エナジー\n/日", Fmt::Num(1), |p| p.energy_per_day),
    ("supportEnergyPerDay", "サポート\nエナジー/日", Fmt::Num(1), |p| p.support_energy_per_day),
    ("supportShardPerDay", "サポート\nゆめかけ/日", Fmt::Num(1), |p| p.support_shard_per_day),
];

/// 厳選の列の種類(キー, 見出し)。本家 index.vue の evaluateList
const EVAL_KINDS: [(&str, &str); 5] = [("energy", ""), ("specialty", "得意"), ("berry", "きのみ"), ("food", "食材"), ("skill", "スキル")];

/// 表示モード(本家 index.vue の mode)。本家と同じく保存しない
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
enum Mode {
    #[default]
    Normal,
    /// ボックス整理(簡易)
    Cleaning,
    /// ボックス整理(詳細)
    CleaningDetail,
    /// アメブ
    CandyBoost,
    /// まっしろミント
    PureMint,
}

impl Mode {
    const ALL: [(Mode, &str); 5] = [
        (Mode::Normal, "通常"),
        (Mode::Cleaning, "ボックス整理(簡易)"),
        (Mode::CleaningDetail, "ボックス整理(詳細)"),
        (Mode::CandyBoost, "アメブ"),
        (Mode::PureMint, "まっしろミント"),
    ];

    fn cleaning(self) -> bool {
        matches!(self, Mode::Cleaning | Mode::CleaningDetail | Mode::CandyBoost)
    }
}

/// 概算で使ったポケモン(進化を仮定していれば進化後)
fn base_of(p: &BoxPokemon, result: Option<&BoxResult>) -> Option<&'static Pokemon> {
    let m = master();
    result.map(|r| &m.pokemon[r.pokemon.base]).or_else(|| m.pokemon(&p.name))
}

/// 種ポケモン
fn seed_of(base: &Pokemon) -> Option<&'static Pokemon> {
    base.seed.as_deref().and_then(|s| master().pokemon(s))
}

/// 概算結果のポケモンの種ポケ名
fn result_seed(r: &BoxResult) -> Option<&'static str> {
    master().pokemon[r.pokemon.base].seed.as_deref()
}

/// 「アメ情報」の列(キー, 見出し)。先頭3つは入力欄
const CANDY_COLUMNS: [(&str, &str); 11] = [
    ("candy", "所持ｱﾒ"),
    ("training", "目標Lv"),
    ("nextExp", "次Lv迄\nのExp"),
    ("normalCandyNum", "通常\nｱﾒ"),
    ("normalCandyShard", "通常\nゆめかけ"),
    ("boostCandyNum", "ﾌﾞｰｽﾄ\nｱﾒ"),
    ("boostCandyShard", "ﾌﾞｰｽﾄ\nゆめかけ"),
    ("bestBoostCandyNum", "最適\nﾌﾞｰｽﾄ"),
    ("bestBoostCandyShard", "最適ﾌﾞｰｽﾄ\nゆめかけ"),
    ("bestNormalCandyNum", "最適\n通常"),
    ("bestNormalCandyShard", "最適通常\nゆめかけ"),
];

fn require_value(r: &RequireInfo, n: usize) -> Option<f64> {
    match n {
        3 => r.normal_candy_num,
        4 => r.normal_candy_shard,
        5 => r.boost_candy_num,
        6 => r.boost_candy_shard,
        7 => r.best_boost_candy_num,
        8 => r.best_boost_candy_shard,
        9 => r.best_normal_candy_num,
        10 => r.best_normal_candy_shard,
        _ => None,
    }
}

/// 「基礎情報」の列(キー, 見出し)
const BASE_COLUMNS: [(&str, &str); 4] = [("no", "図鑑\nNo"), ("afterList", "最終進化"), ("berryName", "きのみ"), ("skillName", "スキル")];

/// 列見出しの説明(本家 index.vue の help-button)
fn detail_help(title: &str) -> Option<&'static str> {
    match title {
        "エナジー\n/日" => Some("おてつだいボーナスや他ポケモンに影響を与えるスキルの効果を抜きにして、自分自身だけで稼げるエナジーです。"),
        "サポート\nエナジー/日" => Some("おてつだいボーナスやげんき回復系スキル、おてつだいサポートなどによる他ポケモンの効率上昇によって、追加で得られるであろうエナジーです。"),
        "サポート\nゆめかけ/日" => Some("おてつだいボーナスやげんき回復系スキルによる他ポケモンの効率上昇、もしくはゆめのかけらボーナスやリサーチEXPボーナスによって、得られるであろうゆめのかけらの量です。\n現状の実装ではリサーチEXPボーナスもゆめのかけらとして扱ってこの値に含めています。"),
        "整理備考" => Some("✅️がついている項目は「チェックリスト」に該当しているポケモンです。"),
        _ => None,
    }
}

fn fmt_value(v: f64, fmt: Fmt) -> String {
    match fmt {
        Fmt::Num(d) => fmt_fixed(v, d),
        Fmt::Percent(d) => format!("{:.*}%", d, v * 100.0),
    }
}

/// キーワードを OR グループ・AND キーワードへ分割する(AND 優先)。
fn split_keyword_groups(query: &str) -> Vec<Vec<&str>> {
    query
        .split('|')
        .flat_map(|s| s.split(" OR "))
        .map(|group| group.trim().split_whitespace().filter(|&w| w != "AND").collect::<Vec<_>>())
        .filter(|keywords| !keywords.is_empty())
        .collect()
}

/// キーワード絞り込み(本家 index.vue の keyword)。
/// `|` または ` OR ` で OR 分割し、各グループ内は空白または ` AND ` で AND 分割して評価する(AND 優先)。
pub(crate) fn keyword_match(p: &BoxPokemon, query: &str) -> bool {
    let keyword_groups = split_keyword_groups(query);
    if keyword_groups.is_empty() {
        return true;
    }
    keyword_groups.iter().any(|keywords| keywords.iter().all(|kw| keyword_match_single(p, kw)))
}

/// 単一キーワードでの一致判定。名前・メモ・タイプ・きのみ・最終進化・食材(名前とABC)・
/// サブスキル(名前と略称)・性格・スキルのどれかに含まれていればよい
fn keyword_match_single(p: &BoxPokemon, query: &str) -> bool {
    let m = master();
    let base = m.pokemon(&p.name);
    let skill = base.map(|b| m.pokemon_skill(b).name.as_str()).unwrap_or("");
    let food_abc: String = p
        .food_list
        .iter()
        .map(|f| {
            // 本家は見つからないと -1 + 65 = '@'
            let n = base.and_then(|b| b.food_list.iter().position(|x| &x.name == f)).map_or(-1, |i| i as i64);
            char::from_u32((n + 65) as u32).unwrap_or('@')
        })
        .collect();
    let sub_short: Vec<&str> = p.sub_skill_list.iter().filter_map(|n| m.sub_skill(n).map(|s| s.short.as_str())).collect();
    p.name.contains(query)
        || p.memo.as_deref().is_some_and(|x| x.contains(query))
        || base.is_some_and(|b| b.type_name.contains(query) || m.berries[b.berry].name.contains(query) || b.after_list.join(" ").contains(query))
        || p.food_list.join(" ").contains(query)
        || food_abc.contains(query)
        || p.sub_skill_list.join(" ").contains(query)
        || sub_short.join(" ").contains(query)
        || p.nature.contains(query)
        || skill.contains(query)
}

/// ポケモン編集で厳選情報・アメ情報を出すための材料
fn edit_env(shared: &Shared) -> super::pokemon_edit::EditEnv {
    super::pokemon_edit::EditEnv {
        config: shared.sim_config(),
        box_list: shared.box_file.list.clone(),
        table: shared.usable_evaluate_table().cloned(),
    }
}

/// 小数がなければ整数で表示する(JS の数値の文字列化)
fn fmt_js_num(v: f64) -> String {
    super::style::js_num(v)
}

/// 概算をやり直す必要があるかの判定に使う指紋
fn simulate_key(shared: &Shared, mode: Mode) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    mode.hash(&mut h);
    let mut v = shared.config.to_value();
    if let Some(m) = v.as_object_mut() {
        // 表示だけの設定と、本家でも再計算しないアメの設定は除く
        m.remove("pokemonList");
        m.remove("summary");
        m.remove("sortableTable");
        m.remove("candy");
    }
    v.to_string().hash(&mut h);
    shared.ui_setting.all_specialty.hash(&mut h);
    // 目標Lv・次Lv迄のExp は必要アメ数の計算だけに使う
    let list: Vec<BoxPokemon> = shared.box_file.list.iter().map(|p| BoxPokemon { training: None, next_exp: None, ..p.clone() }).collect();
    serde_json::to_string(&list).unwrap_or_default().hash(&mut h);
    if let Some(t) = shared.usable_evaluate_table() {
        format!("{:?}{:?}", t.healer, t.support).hash(&mut h);
        t.pokemon.len().hash(&mut h);
    }
    h.finish()
}

/// 文字列の選択肢から見出しと同じ幅を計算し、列の表示に必要な幅を求める
fn auto_fit_column_width(
    ui: &egui::Ui,
    col: Col,
    setting: &ListSetting,
    rows: &[usize],
    shared: &Shared,
    results: &[Option<BoxResult>],
    lv_pending: &HashMap<usize, f64>,
    sort_mark: &str,
    shiny_lock: bool,
) -> f32 {
    let m = master();
    let list = &shared.box_file.list;
    let config = &shared.config;
    let body_size = egui::TextStyle::Body.resolve(ui.style()).size;
    let text_w = |s: &str, size: f32| -> f32 {
        ui.painter().layout_no_wrap(s.to_string(), egui::FontId::proportional(size), egui::Color32::WHITE).size().x
    };

    let title = col.title(setting);
    let header_w = if matches!(col, Col::FoodNum(_)) {
        20.0_f32.max(text_w(sort_mark, body_size))
    } else {
        let has_filter = matches!(col, Col::Lv | Col::Base(2));
        let full = format!("{title}{sort_mark}");
        let mut w = full.lines().map(|line| text_w(line, body_size)).fold(0.0_f32, f32::max);
        if has_filter {
            w += 22.0;
        }
        w
    };

    let mut cell_w = 0.0_f32;
    for &i in rows {
        let p = &list[i];
        let result = results.get(i).and_then(|r| r.as_ref());
        let w = match col {
            Col::Op => 86.0,
            Col::SeedNo => base_of(p, result).and_then(seed_of).map_or(0.0, |b| text_w(&b.no.to_string(), body_size)),
            Col::PokemonNo => base_of(p, result).map_or(0.0, |b| text_w(&b.no.to_string(), body_size)),
            Col::HitCheck => {
                let mut max_line = 0.0_f32;
                if p.favorite {
                    max_line = max_line.max(text_w("⭐お気に入り", body_size));
                }
                if p.shiny && shiny_lock {
                    max_line = max_line.max(text_w("✨色違い", body_size));
                }
                for hit in result.map_or(&[][..], |r| &r.hit_check_list[..]) {
                    let line_w = match hit {
                        CheckHit::Food(_) => 44.0,
                        _ => text_w("✅", body_size) + 2.0 + text_w(&hit.label(), body_size),
                    };
                    max_line = max_line.max(line_w);
                }
                max_line
            }
            Col::Index => text_w(&format!("{}", i + 1), body_size),
            Col::Name => {
                let name = result.map_or(p.name.as_str(), |r| m.pokemon[r.pokemon.base].name.as_str());
                let pin = if p.fix == Some(1.0) { "📌" } else { "" };
                let fav = if p.favorite { "⭐" } else { "" };
                let before = result.map(|r| r.before_name.as_str()).filter(|b| !b.is_empty() && *b != name);
                let line1 = before.map_or(0.0, |b| text_w(&format!("{b}→"), 10.0)) + text_w(&format!("{pin}{name}{fav}"), body_size);
                let line2 = p.memo.as_deref().filter(|x| !x.is_empty() && !setting.memo).map_or(0.0, |memo| text_w(memo, 10.0));
                line1.max(line2)
            }
            Col::Memo => text_w(p.memo.as_deref().unwrap_or(""), 11.0),
            Col::Lv => {
                let pending = lv_pending.get(&i).copied();
                let label_w = match result {
                    Some(r) if pending.is_none() && r.pokemon.lv != p.lv => {
                        text_w(&format!("{}→", fmt_js_num(p.lv)), 10.0) + text_w(&fmt_js_num(r.pokemon.lv), body_size)
                    }
                    _ => text_w(&fmt_js_num(pending.unwrap_or(p.lv)), body_size),
                };
                28.0 + 6.0 + label_w
            }
            Col::SkillLv => {
                if let Some(r) = result {
                    let sim = &r.pokemon;
                    let base = sim.base();
                    let original = p.skill_lv.filter(|v| *v != 0.0).unwrap_or_else(|| {
                        let names = sim.sub_skill_names();
                        let has = |n: &str| names.contains(&Some(n));
                        let mut lv = base.evolve_lv as f64;
                        if has("スキルレベルアップM") {
                            lv += 2.0;
                        }
                        if has("スキルレベルアップS") {
                            lv += 1.0;
                        }
                        lv.min(master().pokemon_skill(base).max_lv() as f64)
                    });
                    let mut w = text_w(&fmt_js_num(original), body_size);
                    if original < sim.fixed_skill_lv {
                        w += 4.0 + text_w("→", 10.0) + text_w(&fmt_js_num(sim.fixed_skill_lv), body_size);
                    }
                    w
                } else {
                    0.0
                }
            }
            Col::Food => (p.food_list.len() as f32) * 24.0 + (p.food_list.len().saturating_sub(1) as f32) * 2.0,
            Col::Sub(slot) => {
                if let Some(name) = p.sub_skill_list.get(slot) {
                    let enabled = result.and_then(|r| r.pokemon.sub_skill_list.get(slot).copied().flatten()).map(|idx| &m.sub_skills[idx]);
                    let sub = enabled.or_else(|| m.sub_skill(name));
                    let text = sub.map_or("-", |x| sub_skill_short_text(x, setting.sub_skill_short));
                    let size = body_size * 0.8;
                    let min_chip = size * sub_skill_chip_em(setting.sub_skill_short);
                    min_chip.max(text_w(text, size) + 4.0)
                } else {
                    0.0
                }
            }
            Col::Nature => {
                let has_effect = m.nature(&p.nature).is_some_and(|n| n.good_short.is_some() || n.weak_short.is_some());
                text_w(&p.nature, body_size) + if has_effect { body_size * 0.65 * 2.0 + 6.0 } else { 0.0 }
            }
            Col::Score => result.map_or(0.0, |r| text_w(&fmt_fixed(r.pokemon.score, 1), body_size)),
            Col::Eval(k, lv, value) => {
                let key = EVAL_KINDS[k].0;
                eval_rows(result, k, lv, value, setting.select_detail)
                    .into_iter()
                    .map(|(after, v, _, diff)| {
                        let name_w = if after.is_empty() { 0.0 } else { text_w(&after, 11.0) + 4.0 };
                        let val_w = text_w(&v.map_or_else(|| "-".to_string(), |x| eval_text(x, key, value)), body_size);
                        let diff_w = diff.map_or(0.0, |d| {
                            let sign = if d >= 0.0 { "+" } else { "" };
                            text_w(&format!("({sign}{})", eval_text(d, key, value)), 10.0) + 3.0
                        });
                        name_w + val_w + diff_w
                    })
                    .fold(0.0_f32, f32::max)
            }
            Col::EvalAvg(k, geometric) => {
                let key = EVAL_KINDS[k].0;
                let levels = config.select_evaluate.enabled_levels();
                eval_avg_rows(result, k, &levels, geometric, setting.select_detail)
                    .into_iter()
                    .map(|(after, v, _, diff)| {
                        let name_w = if after.is_empty() { 0.0 } else { text_w(&after, 11.0) + 4.0 };
                        let val_w = text_w(&v.map_or_else(|| "-".to_string(), |x| eval_text(x, key, false)), body_size);
                        let diff_w = diff.map_or(0.0, |d| {
                            let sign = if d >= 0.0 { "+" } else { "" };
                            text_w(&format!("({sign}{})", eval_text(d, key, false)), 10.0) + 3.0
                        });
                        name_w + val_w + diff_w
                    })
                    .fold(0.0_f32, f32::max)
            }
            Col::Candy(0..=2) => 56.0,
            Col::Candy(n) => {
                let require = calc_require_info(p, result.and_then(|r| r.pokemon.nature).map(|idx| &m.natures[idx]), &config.candy);
                require_value(&require, n).map_or(0.0, |v| text_w(&fmt_fixed(v, 0), body_size))
            }
            Col::Base(n) => match m.pokemon(&p.name) {
                Some(b) => match n {
                    0 => text_w(&b.no.to_string(), body_size),
                    1 => {
                        let list_after = result.map_or(&b.after_list, |r| &r.pokemon.after_list);
                        let text = match list_after.len() {
                            0 => String::new(),
                            1 => short_pokemon_name(&list_after[0]),
                            _ => format!("{}等", short_pokemon_name(&list_after[0])),
                        };
                        text_w(&text, 11.0)
                    }
                    2 => text_w(&m.berries[b.berry].name, body_size),
                    _ => text_w(&m.pokemon_skill(b).name, body_size),
                },
                None => 0.0,
            },
            Col::SleepTime => {
                let pad = ui.spacing().button_padding.x * 2.0;
                ["200", "500", "1000", "2000"].iter().map(|s| text_w(s, 11.0) + pad).sum::<f32>() + 3.0 * 3.0
            }
            Col::FoodNum(n) => result.map_or(0.0, |r| text_w(&fmt_fixed(r.pokemon.food_count.get(n).copied().unwrap_or(0.0), 1), body_size)),
            Col::Detail(n) => {
                let (_, _, fmt, get) = DETAIL_COLUMNS[n];
                result.map_or(0.0, |r| text_w(&fmt_value(get(&r.pokemon), fmt), body_size))
            }
        };
        cell_w = cell_w.max(w);
    }

    let (_, min_w) = col.width_bounds(setting);
    (header_w.max(cell_w) + 10.0).max(min_w)
}

fn de_sub_skill_short<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(match v {
        serde_json::Value::Bool(b) => u8::from(b),
        serde_json::Value::Number(n) => n.as_u64().unwrap_or(1).min(2) as u8,
        _ => 1,
    })
}

fn sub_skill_short_text(sub: &pokesle_core::data::SubSkill, short: u8) -> &str {
    match short {
        0 => sub.name.as_str(),
        2 => sub.short2.as_str(),
        _ => sub.short.as_str(),
    }
}

fn sub_skill_chip_em(short: u8) -> f32 {
    match short {
        0 => 11.5,
        2 => 3.5,
        _ => 5.0,
    }
}

/// ボックス一覧の表示設定(本家 `config.pokemonList`)
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ListSetting {
    #[serde(deserialize_with = "de_sub_skill_short")]
    sub_skill_short: u8,
    memo: bool,
    pub(crate) sleep_time: bool,
    /// 0: 非表示、1: 総合スコアのみ、2: 総合スコア＆とくい、3: 総合スコア＆きのみ＆食材＆スキル
    evaluate_list: f64,
    select_energy: bool,
    select_detail: bool,
    candy: bool,
    base_info: bool,
    food_info: bool,
    simulated_info: bool,
    fix_score: bool,
    pub(crate) page_unit: Option<f64>,
    #[serde(default, rename = "candyBoostIncludeNormal")]
    candy_boost_include_normal: bool,
    cleaning: CleaningSetting,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// 本家 `config.pokemonList.cleaning`
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CleaningSetting {
    /// 色違いも整理備考に表示する
    shiny_lock: bool,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for CleaningSetting {
    fn default() -> Self {
        CleaningSetting { shiny_lock: true, extra: Default::default() }
    }
}

impl Default for ListSetting {
    /// 本家 default-config.ts の初期値
    fn default() -> Self {
        ListSetting {
            sub_skill_short: 1,
            memo: false,
            sleep_time: false,
            evaluate_list: 2.0,
            select_energy: false,
            select_detail: false,
            candy: false,
            base_info: true,
            food_info: false,
            simulated_info: false,
            fix_score: false,
            page_unit: Some(50.0),
            candy_boost_include_normal: false,
            cleaning: CleaningSetting::default(),
            extra: Default::default(),
        }
    }
}

impl ListSetting {
    pub(crate) fn load(shared: &Shared) -> ListSetting {
        shared.config.extra.get("pokemonList").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
    }

    pub(crate) fn save(&self, shared: &mut Shared) {
        shared.config.extra.insert("pokemonList".into(), serde_json::to_value(self).expect("表示設定"));
        shared.save_config();
    }

    /// 1ページの件数(0 以下・未設定ならページ分けしない)
    fn page_unit(&self) -> Option<usize> {
        self.page_unit.filter(|x| *x >= 1.0).map(|x| x as usize)
    }
}

/// 並べ替えに使う値(本家 sortable-table.vue の getSortKey)
#[derive(PartialEq, PartialOrd)]
enum SortValue {
    Num(f64),
    Str(String),
}

/// 設定 `sortableTable.pokemonList2.sort`(本家と同じ場所): 並べ替えの条件(列のキー, 1=昇順 / -1=降順)
fn sort_info(shared: &Shared) -> Vec<(String, i8)> {
    let list = shared.config.extra.get("sortableTable").and_then(|v| v.get("pokemonList2")).and_then(|v| v.get("sort")).and_then(|v| v.as_array());
    list.into_iter()
        .flatten()
        .filter_map(|x| Some((x.get("key")?.as_str()?.to_string(), if x.get("direction")?.as_i64()? < 0 { -1 } else { 1 })))
        .collect()
}

fn set_sort_info(shared: &mut Shared, sort: &[(String, i8)]) {
    let table = shared.config.extra.entry("sortableTable").or_insert_with(|| serde_json::json!({}));
    if let Some(table) = table.as_object_mut()
        && let Some(map) = table.entry("pokemonList2").or_insert_with(|| serde_json::json!({ "hiddenColumn": [] })).as_object_mut()
    {
        let value = sort.iter().map(|(key, dir)| serde_json::json!({ "key": key, "direction": dir })).collect();
        map.insert("sort".into(), serde_json::Value::Array(value));
    }
    shared.save_config();
}

/// 見出しのクリックで並べ替えを切り替える(本家 setSort)
/// `desc_first` が true なら 降順 → 昇順 → 解除、false なら 昇順 → 降順 → 解除。
/// Shift+クリック: 並べ替えの条件を後ろに追加する
fn toggle_sort(sort: &mut Vec<(String, i8)>, key: &str, shift: bool, desc_first: bool) {
    let first_dir: i8 = if desc_first { -1 } else { 1 };
    if shift {
        match sort.last_mut() {
            Some((k, dir)) if k == key => {
                if *dir == first_dir {
                    *dir = -first_dir;
                } else {
                    sort.pop();
                }
            }
            _ => {
                sort.retain(|(k, _)| k != key);
                sort.push((key.to_string(), first_dir));
            }
        }
    } else {
        match sort.first() {
            Some((k, dir)) if k == key && *dir == first_dir => *sort = vec![(key.to_string(), -first_dir)],
            Some((k, _)) if k == key => sort.clear(),
            _ => *sort = vec![(key.to_string(), first_dir)],
        }
    }
}

/// ボックス一覧の列
#[derive(Clone, Copy, PartialEq)]
enum Col {
    /// 選択・編集・削除・固定/除外の列(いつも先頭で、入れ替えない)
    Op,
    /// 種ポケの図鑑No(ボックス整理)
    SeedNo,
    /// 図鑑No(ボックス整理)
    PokemonNo,
    Index,
    Name,
    /// 整理備考(ボックス整理)
    HitCheck,
    Memo,
    Lv,
    Food,
    SkillLv,
    Sub(usize),
    Nature,
    Score,
    /// 厳選(EVAL_KINDS の位置, レベル, 元値なら true)
    Eval(usize, EvalLv, bool),
    /// 厳選の平均/相乗平均(EVAL_KINDS の位置, 相乗平均なら true)
    EvalAvg(usize, bool),
    Candy(usize),
    Base(usize),
    SleepTime,
    /// 食材ごとの1日の個数(食材インデックス)
    FoodNum(usize),
    Detail(usize),
}

impl Col {
    /// 表示設定で出す列(最初の並び)
    fn all(setting: &ListSetting, levels: &[u32], mode: Mode) -> Vec<Col> {
        let mut list = Vec::new();
        if mode.cleaning() {
            list.extend([Col::SeedNo, Col::PokemonNo]);
        }
        list.extend([Col::Index, Col::Name]);
        if mode.cleaning() {
            list.push(Col::HitCheck);
        }
        if setting.memo {
            list.push(Col::Memo);
        }
        list.extend([Col::Lv, Col::Food, Col::SkillLv]);
        list.extend((0..SUB_SKILL_LV.len()).map(Col::Sub));
        list.extend([Col::Nature, Col::Score]);
        let kinds: &[usize] = match setting.evaluate_list as i32 {
            1 => &[0],
            2 => &[0, 1],
            3 => &[0, 2, 3, 4],
            _ => &[],
        };
        for &k in kinds {
            list.push(Col::Eval(k, EvalLv::Max, false));
            list.push(Col::EvalAvg(k, false));
            list.push(Col::EvalAvg(k, true));
            for &lv in levels {
                list.push(Col::Eval(k, EvalLv::Lv(lv), false));
                if setting.select_energy {
                    list.push(Col::Eval(k, EvalLv::Lv(lv), true));
                }
            }
        }
        if setting.candy || mode == Mode::CandyBoost {
            list.extend((0..CANDY_COLUMNS.len()).map(Col::Candy));
        }
        if setting.base_info {
            list.extend((0..BASE_COLUMNS.len()).map(Col::Base));
        }
        if setting.sleep_time {
            list.push(Col::SleepTime);
        }
        if setting.food_info {
            list.extend((0..master().foods.len()).map(Col::FoodNum));
        }
        if setting.simulated_info {
            list.extend((0..DETAIL_COLUMNS.len()).map(Col::Detail));
        }
        list
    }

    /// 最初のクリックで降順にする列か(番号・Lv・文字列以外の数値列)
    fn sort_descending_first(self) -> bool {
        match self {
            Col::Score | Col::Eval(..) | Col::EvalAvg(..) | Col::SleepTime | Col::FoodNum(_) | Col::Detail(_) => true,
            Col::Candy(n) => n != 1, // 目標Lv(training) 以外は数値列として降順優先
            Col::Op
            | Col::SeedNo
            | Col::PokemonNo
            | Col::Index
            | Col::Name
            | Col::HitCheck
            | Col::Memo
            | Col::Lv
            | Col::Food
            | Col::SkillLv
            | Col::Sub(_)
            | Col::Nature
            | Col::Base(_) => false,
        }
    }

    /// 並べ替え・列の並びの保存に使うキー(本家と同じ)
    fn key(self) -> String {
        match self {
            Col::Op => "edit".into(),
            Col::SeedNo => "pokemonSeedNo".into(),
            Col::PokemonNo => "pokemonNo".into(),
            Col::HitCheck => "hitCheckList".into(),
            Col::Index => "index".into(),
            Col::Name => "name".into(),
            Col::Memo => "memo".into(),
            Col::Lv => "lv".into(),
            Col::Food => "foodNameList".into(),
            Col::SkillLv => "skillLv".into(),
            Col::Sub(slot) => format!("subSkill{}", SUB_SKILL_LV[slot]),
            Col::Nature => "natureName".into(),
            Col::Score => "score".into(),
            Col::Eval(k, lv, value) => {
                let lv = match lv {
                    EvalLv::Max => "max".to_string(),
                    EvalLv::Lv(lv) => lv.to_string(),
                };
                format!("{}_{}_{lv}", EVAL_KINDS[k].0, if value { "value" } else { "percentile" })
            }
            Col::EvalAvg(k, geometric) => {
                format!("{}_percentile_{}", EVAL_KINDS[k].0, if geometric { "geometricMean" } else { "average" })
            }
            Col::Candy(n) => CANDY_COLUMNS[n].0.into(),
            Col::Base(n) => BASE_COLUMNS[n].0.into(),
            Col::SleepTime => "sleepTime".into(),
            Col::FoodNum(n) => master().foods[n].name.clone(),
            Col::Detail(n) => DETAIL_COLUMNS[n].0.into(),
        }
    }

    fn title(self, setting: &ListSetting) -> String {
        match self {
            Col::Op => String::new(),
            Col::SeedNo => "種ポケ\n図鑑No".into(),
            Col::PokemonNo => "図鑑\nNo".into(),
            Col::HitCheck => "整理備考".into(),
            Col::Index => "No".into(),
            Col::Name => "名前".into(),
            Col::Memo => "メモ".into(),
            Col::Lv => "Lv".into(),
            Col::Food => "食材".into(),
            Col::SkillLv => "ｽｷﾙ\nLv".into(),
            Col::Sub(slot) => if setting.sub_skill_short > 0 { format!("サブ{}", SUB_SKILL_LV[slot]) } else { format!("サブスキル{}", SUB_SKILL_LV[slot]) },
            Col::Nature => "性格".into(),
            Col::Score => "スコア".into(),
            Col::Eval(k, lv, value) => {
                let (key, name) = EVAL_KINDS[k];
                let lv = match lv {
                    EvalLv::Max => "最大".to_string(),
                    EvalLv::Lv(lv) => lv.to_string(),
                };
                if value {
                    format!("{name}{}\n({lv})", if key == "energy" { "エナジー" } else { "数量" })
                } else {
                    format!("{name}厳選\n({lv})")
                }
            }
            Col::EvalAvg(k, geometric) => {
                format!("{}厳選\n({})", EVAL_KINDS[k].1, if geometric { "相乗平均" } else { "平均" })
            }
            Col::Candy(n) => CANDY_COLUMNS[n].1.into(),
            Col::Base(n) => BASE_COLUMNS[n].1.into(),
            Col::SleepTime => "睡眠時間".into(),
            Col::FoodNum(n) => master().foods[n].name.clone(),
            Col::Detail(n) => DETAIL_COLUMNS[n].1.into(),
        }
    }

    /// 列の初期幅と最小幅
    fn width_bounds(self, setting: &ListSetting) -> (f32, f32) {
        match self {
            Col::Op => (86.0, 86.0),
            Col::SeedNo | Col::PokemonNo => (60.0, 32.0),
            Col::HitCheck => (150.0, 60.0),
            Col::Index => (36.0, 24.0),
            Col::Name => (150.0, 80.0),
            Col::Memo => (120.0, 40.0),
            Col::Lv => (74.0, 62.0),
            Col::SkillLv => (40.0, 24.0),
            Col::Food => (84.0, 40.0),
            Col::Sub(_) => (
                match setting.sub_skill_short {
                    0 => 150.0,
                    2 => 54.0,
                    _ => 72.0,
                },
                32.0,
            ),
            Col::Nature => (80.0, 24.0),
            Col::Score => (90.0, 24.0),
            Col::Eval(..) | Col::EvalAvg(..) => (if setting.select_detail { 180.0 } else { 90.0 }, 40.0),
            Col::Candy(_) => (64.0, 32.0),
            Col::Base(1) => (130.0, 40.0),
            Col::Base(_) => (90.0, 32.0),
            Col::SleepTime => (176.0, 140.0),
            Col::FoodNum(_) => (60.0, 32.0),
            Col::Detail(_) => (84.0, 32.0),
        }
    }

    /// 列の幅(width は覚えている幅。無ければ最初の幅)
    fn width(self, width: Option<f32>, setting: &ListSetting) -> Column {
        let (initial, min) = self.width_bounds(setting);
        Column::initial(width.unwrap_or(initial).max(min)).at_least(min)
    }

    /// 2行の見出しか
    fn tall_header(self, setting: &ListSetting) -> bool {
        self.title(setting).contains('\n') || matches!(self, Col::FoodNum(_))
    }
}

/// 本家 sortable-table の fixColumn(操作列を除く列の数 n)を当てはめた、左に固定する列の数。
/// 本家はサブスキル5つで1列なので、続けて並んだサブスキルの列は1列と数える
fn fixed_count(columns: &[Col], n: usize) -> usize {
    let mut count = 0;
    for (k, c) in columns.iter().enumerate() {
        let joined = matches!(c, Col::Sub(_)) && k > 0 && matches!(columns[k - 1], Col::Sub(_));
        if !joined {
            if count == n {
                return k;
            }
            count += 1;
        }
    }
    columns.len()
}

/// 表の中での操作(描画後にまとめて反映する)
enum TableEvent {
    /// 並べ替え(列のキー, Shift)
    Sort(String, bool),
    /// 測った列の幅
    Width(String, f32),
    /// 区切り線ダブルクリックで列幅を自動調整する
    AutoFit(Col),
    /// 列の入れ替え(動かす列, 入れる先の列, 先の列の後ろか)
    Move(Col, Col, bool),
    ResetOrder,
    /// 列を非表示にする(列のキー)
    Hide(String),
    /// 非表示の列を表示する(列のキー。None は全て)
    Show(Option<String>),
    SelectAll(bool),
    Toggle(usize),
    /// ▲▼で変えたLv(ボックス位置, Lv)。「Lvを更新」まで保存しない
    Lv(usize, f64),
    Action(RowAction),
    Cell(CellEdit),
    /// 厳選詳細を開く(ボックス位置, 進化先, レベル)
    Detail(usize, String, u32),
    /// 列フィルタのポップアップを開く
    OpenFilter(FilterCol, egui::Pos2),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterCol {
    Lv,
    Berry,
}

enum FilterPopup {
    Lv { min: u32, max: u32, pos: egui::Pos2 },
    Berry { selected: HashSet<String>, pos: egui::Pos2 },
}

/// 列の並びと幅の保存場所(本家に無い項目なので、設定ではなくウインドウ位置と同じ window.ron に入れる)
fn column_order_id() -> egui::Id {
    egui::Id::new("box_column_order")
}

fn hidden_columns_id() -> egui::Id {
    egui::Id::new("box_hidden_columns")
}

/// 非表示にした列のキー
fn hidden_columns(ctx: &egui::Context) -> Vec<String> {
    ctx.data_mut(|d| d.get_persisted(hidden_columns_id())).unwrap_or_default()
}

fn set_hidden_columns(ctx: &egui::Context, keys: Vec<String>) {
    if keys.is_empty() {
        ctx.data_mut(|d| d.remove::<Vec<String>>(hidden_columns_id()));
    } else {
        ctx.data_mut(|d| d.insert_persisted(hidden_columns_id(), keys));
    }
}

fn column_width_id() -> egui::Id {
    egui::Id::new("box_column_width")
}

/// 保存された列の並び。保存に無い列は、最初の並びで直前にある列の後ろに入れる
fn column_order(ctx: &egui::Context, all: &[Col]) -> Vec<Col> {
    let saved: Vec<String> = ctx.data_mut(|d| d.get_persisted(column_order_id())).unwrap_or_default();
    let mut order: Vec<Col> = saved.iter().filter_map(|k| all.iter().copied().find(|c| c.key() == *k)).collect();
    let mut last = None;
    for &c in all {
        match order.iter().position(|x| *x == c) {
            Some(n) => last = Some(n),
            None => {
                let n = last.map_or(0, |n| n + 1);
                order.insert(n, c);
                last = Some(n);
            }
        }
    }
    order
}

/// 列の並びを保存する(None は最初の並びに戻す)。表示していない列の位置も残す
fn set_column_order(ctx: &egui::Context, order: Option<&[Col]>) {
    match order {
        Some(order) => {
            let mut keys: Vec<String> = order.iter().map(|c| c.key()).collect();
            let saved: Vec<String> = ctx.data_mut(|d| d.get_persisted(column_order_id())).unwrap_or_default();
            for (i, k) in saved.iter().enumerate() {
                if !keys.contains(k) {
                    // 保存済みの並びで直前にあった列の後ろへ
                    let pos = saved[..i].iter().rev().find_map(|p| keys.iter().position(|x| x == p)).map_or(0, |n| n + 1);
                    keys.insert(pos, k.clone());
                }
            }
            ctx.data_mut(|d| d.insert_persisted(column_order_id(), keys))
        }
        None => ctx.data_mut(|d| d.remove::<Vec<String>>(column_order_id())),
    }
}

/// 列のキー → 幅
fn column_widths(ctx: &egui::Context) -> HashMap<String, f32> {
    ctx.data_mut(|d| d.get_persisted(column_width_id())).unwrap_or_default()
}

fn set_column_widths(ctx: &egui::Context, widths: HashMap<String, f32>) {
    ctx.data_mut(|d| d.insert_persisted(column_width_id(), widths));
}

/// 表の中で入力した値(描画後にまとめて反映する)
enum CellEdit {
    Candy(String, Option<f64>),
    Training(usize, Option<f64>),
    NextExp(usize, Option<f64>),
    SleepTime(usize, Option<f64>),
}

/// 厳選の値の表示(本家 evaluate-result.vue)
fn eval_text(v: f64, key: &str, value: bool) -> String {
    if !value {
        format!("{}%", to_fixed(v * 100.0, 1))
    } else if key != "energy" {
        to_fixed(v, 1)
    } else {
        fmt_num(v)
    }
}

/// まっしろミントでの元の性格との差(本家 evaluate-result.vue)
fn diff_text(d: f64, key: &str, value: bool) -> String {
    let sign = if d > 0.0 { "+" } else { "" };
    if !value {
        format!("{sign}{}%", to_fixed(d * 100.0, 1))
    } else if key != "energy" {
        format!("{sign}{}", to_fixed(d, 1))
    } else {
        format!("{sign}{}", fmt_num(pokesle_core::js::round(d)))
    }
}

/// 厳選の値の進化先一覧(進化先名, 値, 最良か, まっしろミントでの差)。表示設定「最適でない進化先の厳選値も表示」なら全進化先
fn eval_rows(result: Option<&BoxResult>, k: usize, lv: EvalLv, value: bool, detail: bool) -> Vec<(String, Option<f64>, bool, Option<f64>)> {
    let m = master();
    let key = EVAL_KINDS[k].0;
    let Some(r) = result else { return Vec::new() };
    let Some(e) = r.evaluate_result.as_ref() else { return Vec::new() };
    let best = e.best.get(&lv).and_then(|b| b.get(key)).and_then(|x| x.name.clone());
    let after: Vec<String> = if detail { m.pokemon[r.pokemon.base].after_list.clone() } else { best.clone().into_iter().collect() };
    let multi = after.len() > 1;
    after
        .into_iter()
        .map(|a| {
            let info = e.get(lv, &a).and_then(|x| x.get(key));
            let pick = |x: &pokesle_core::evaluate_table::EvalInfo| if value { x.value } else { x.score };
            let original = info.map(pick).filter(|x| !x.is_nan());
            // まっしろミントの評価があればそちらを出し、元の性格との差を添える
            let (v, diff) = match info.and_then(|x| x.pure_mint.as_deref()) {
                Some(pm) => {
                    let v = Some(pick(pm)).filter(|x| !x.is_nan());
                    (v, v.zip(original).map(|(a, b)| a - b))
                }
                None => (original, None),
            };
            let is_best = multi && best.as_deref() == Some(a.as_str());
            (a, v, is_best, diff)
        })
        .collect()
}

/// 厳選の平均/相乗平均の進化先一覧(本家 evaluate-result.vue の average 表示)
fn eval_avg_rows(result: Option<&BoxResult>, k: usize, levels: &[u32], geometric: bool, detail: bool) -> Vec<(String, Option<f64>, bool, Option<f64>)> {
    let m = master();
    let key = EVAL_KINDS[k].0;
    let Some(r) = result else { return Vec::new() };
    let Some(e) = r.evaluate_result.as_ref() else { return Vec::new() };
    let avg = e.evaluation_average(levels, key, geometric);
    let best = avg.best.as_ref().map(|(n, _)| n.clone());
    let after: Vec<String> = if detail {
        if avg.by_name.is_empty() {
            m.pokemon[r.pokemon.base].after_list.clone()
        } else {
            avg.by_name.iter().map(|(n, _)| n.clone()).collect()
        }
    } else {
        best.clone().into_iter().collect()
    };
    let multi = after.len() > 1;
    after
        .into_iter()
        .map(|a| {
            let entry = avg.by_name.iter().find(|(n, _)| n == &a).map(|(_, x)| x);
            let original = entry.map(|x| x.score).filter(|x| !x.is_nan());
            let (v, diff) = match entry.and_then(|x| x.pure_mint_score) {
                Some(pm) if !pm.is_nan() => (Some(pm), original.map(|o| pm - o)),
                _ => (original, None),
            };
            let is_best = multi && best.as_deref() == Some(a.as_str());
            (a, v, is_best, diff)
        })
        .collect()
}

#[derive(Default)]
pub struct BoxView {
    search: String,
    edit: Option<PokemonEdit>,
    import_open: bool,
    import_text: String,
    import_message: String,
    export_text: String,
    simulate_job: Option<Job<Vec<BoxResult>>>,
    /// 概算に使った設定・ボックス・厳選テーブルの指紋
    simulate_key: Option<u64>,
    /// ボックス位置 → 概算結果(いつ育モードを除く)
    results: Vec<Option<BoxResult>>,
    error: String,
    /// 表示中のページ(0 始まり)
    page: usize,
    /// 選択中のポケモン(ボックス位置)。まとめて削除予定にする(本家 selectedPokemonList)
    selected: HashSet<usize>,
    /// 削除予定のポケモン(ボックス位置)。横線を引いておき、画面遷移や終了時に消す
    delete_pending: HashSet<usize>,
    /// 削除の確認(メッセージ, 消すボックス位置)
    confirm_delete: Option<(String, Vec<usize>)>,
    /// 一覧の縦のスクロール位置(左右の表で揃える)
    scroll_offset: f32,
    /// マウスが乗っている行(左右の表で揃える)
    hover_row: Option<usize>,
    mode: Mode,
    /// ボックス整理(詳細)のタブ(0: サマリー情報、1: 詳細)
    detail_tab: usize,
    /// ボックス整理(詳細)で確認中の最終進化ポケモン
    detail_pokemon: Option<String>,
    /// ボックス整理(詳細)で絞り込み中の種ポケ
    detail_seed: Option<String>,
    /// サマリー情報の並べ替え(列のキー, 1=昇順 / -1=降順)
    summary_sort: Vec<(String, i8)>,
    /// 列幅自動調整時にテーブルの状態を再初期化するための世代番号
    width_epoch: u64,
    /// 厳選値のクリックで開いた厳選詳細
    detail: Option<EvaluateDetail>,
    /// ▲▼で変えたが、まだ更新していないLv(ボックス位置 → Lv)
    lv_pending: HashMap<usize, f64>,
    /// 更新したポケモンの更新前のLv(ボックス位置 → Lv)。他の画面から戻るまで、並べ替えにはこちらを使う
    sort_lv: HashMap<usize, f64>,
    /// 前回この画面を描いた egui のパス番号(他の画面から戻ったかの判定)
    last_pass: u64,
    /// Lv 列のフィルタ(最小, 最大)
    lv_filter: Option<(u32, u32)>,
    /// きのみ列のフィルタ(空なら絞り込みなし)
    berry_filter: HashSet<String>,
    /// 開いている列フィルタの編集状態
    filter_popup: Option<FilterPopup>,
}

/// 一覧の操作列でのクリック
enum RowAction {
    Edit(usize),
    Delete(usize),
    /// 固定・除外の切り替え(None なら 未設定→固定→除外→未設定 の順に進める)
    Fix(usize, Option<Option<f64>>),
    /// お気に入りの切り替え(ボックス整理)
    Favorite(usize),
    /// ボックス内の位置を動かす(ボックス位置, 動かす数)
    Move(usize, i32),
}

impl BoxView {
    /// 見た目の確認用(デバッグ版のみ): 表示モードを指定して起動する
    #[cfg(debug_assertions)]
    pub fn debug_mode(&mut self, mode: &str) {
        self.mode = match mode {
            "cleaning" => Mode::Cleaning,
            "cleaning_detail" | "cleaning_detail1" => Mode::CleaningDetail,
            "candy_boost" | "candyBoost" => Mode::CandyBoost,
            "pure_mint" => Mode::PureMint,
            _ => Mode::Normal,
        };
        self.detail_tab = (mode == "cleaning_detail1") as usize;
    }

    /// ボックスの並び替え・保存・削除後に概算結果と保留中の Lv 状態を破棄し、再計算を促す
    fn clear_results(&mut self) {
        self.results.clear();
        self.simulate_key = None;
        self.lv_pending.clear();
        self.sort_lv.clear();
    }

    /// 削除予定(横線)のポケモンを実際に削除して保存する
    pub fn commit_pending_deletes(&mut self, shared: &mut Shared) {
        if self.delete_pending.is_empty() {
            return;
        }
        let mut list: Vec<usize> = self.delete_pending.drain().collect();
        self.delete_indices(shared, &mut list);
    }

    /// 指定したインデックスのポケモンをボックスから削除して保存する
    fn delete_indices(&mut self, shared: &mut Shared, list: &mut Vec<usize>) {
        // 後ろから消して位置がずれないようにする
        list.sort_unstable_by(|a, b| b.cmp(a));
        list.dedup();
        let mut removed = false;
        for &i in list.iter() {
            if i < shared.box_file.list.len() {
                shared.box_file.list.remove(i);
                shift_set_on_remove(&mut self.selected, i);
                shift_set_on_remove(&mut self.delete_pending, i);
                removed = true;
            }
        }
        if removed {
            shared.save_box();
            self.clear_results();
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, shared: &mut Shared) {
        // 他の画面を挟んで戻ってきたら、Lv更新で保留していた並べ替えを反映する。未更新のLvは捨てる
        let pass = ui.ctx().cumulative_pass_nr();
        if pass > self.last_pass + 1 {
            self.sort_lv.clear();
            self.lv_pending.clear();
        }
        self.last_pass = pass;
        self.poll_jobs(shared);

        // 1段目: 共通設定と表示設定(本家 index.vue)
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
            changed |= common_setting::ui_with_growth(ui, &mut shared.config, &shared.box_file.list, self.mode == Mode::CandyBoost);
            display_setting(ui, shared);
        });
        if changed {
            shared.save_config();
        }
        // 2段目: キーワード
        ui.add_space(5.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
            style::th(ui, "表示モード");
            let label = Mode::ALL.iter().find(|(m, _)| *m == self.mode).map_or("", |(_, l)| *l);
            egui::ComboBox::from_id_salt("box_mode").selected_text(label).show_ui(ui, |ui| {
                for (m, l) in Mode::ALL {
                    if ui.selectable_value(&mut self.mode, m, l).changed() {
                        self.page = 0;
                    }
                }
            });
            ui.add_space(5.0);
            style::th(ui, "キーワード");
            if ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("名前、食材名、スキル名など").desired_width(200.0)).changed() {
                self.page = 0;
            }
            ui.add_space(5.0);
            style::th(ui, "ボックス整理");
            // お気に入りは選べない(本家 selectedPokemonList)
            self.selected.retain(|&i| shared.box_file.list.get(i).is_some_and(|p| !p.favorite));
            self.delete_pending.retain(|&i| shared.box_file.list.get(i).is_some_and(|p| !p.favorite));
            let selected_n = self.selected.len();
            let cancel_n = self.selected.iter().filter(|i| self.delete_pending.contains(i)).count();
            if cancel_n > 0 {
                let r = style::form_button(ui, &format!("選択したポケモン({cancel_n}匹)の削除をやめる"), style::ButtonKind::Normal)
                    .on_hover_text("選択したポケモンの削除予定(横線)を取り消します");
                if r.clicked() {
                    self.delete_pending.retain(|i| !self.selected.contains(i));
                    self.selected.clear();
                }
            } else {
                let r = ui
                    .add_enabled_ui(selected_n > 0, |ui| style::form_button(ui, &format!("選択したポケモン({selected_n}匹)を削除"), style::ButtonKind::Important))
                    .inner
                    .on_hover_text("選択したポケモンに削除予定の印(横線)を付けます。画面を移動するかアプリを閉じると削除されます");
                if r.clicked() {
                    self.delete_pending.extend(self.selected.drain());
                }
            }
            self.lv_pending.retain(|&i, lv| shared.box_file.list.get(i).is_some_and(|p| p.lv != *lv));
            let n = self.lv_pending.len();
            let r = ui.add_enabled_ui(n > 0, |ui| style::form_button(ui, &format!("Lvを更新({n}匹)"), style::ButtonKind::Execute)).inner;
            if r.clicked() {
                for (i, lv) in self.lv_pending.drain() {
                    let p = &mut shared.box_file.list[i];
                    self.sort_lv.entry(i).or_insert(p.lv);
                    p.lv = lv;
                }
                shared.save_box();
            }
            let r = ui.add_enabled_ui(n > 0, |ui| style::form_button(ui, "Lvの変更を破棄", style::ButtonKind::Normal)).inner;
            if r.clicked() {
                self.lv_pending.clear();
            }
            let r = ui.add_enabled_ui(selected_n > 0, |ui| style::form_button(ui, "選択を解除", style::ButtonKind::Normal)).inner.on_hover_text("選択中のポケモンをすべて解除します");
            if r.clicked() {
                self.selected.clear();
            }
            let pending_n = self.delete_pending.len();
            if pending_n > 0 {
                ui.label(egui::RichText::new(format!("削除予定キャラ（{pending_n}体）あり")).size(16.0).strong().color(style::shortage()));
            }
            if self.mode.cleaning() {
                let mut s = ListSetting::load(shared);
                if ui.checkbox(&mut s.cleaning.shiny_lock, "色違いも整理備考に表示する").changed() {
                    s.save(shared);
                }
            }
        });
        if self.mode == Mode::CandyBoost {
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 5.0);
                style::th(ui, "アメブースト");
                let mut candy_changed = false;
                ui.label("EXP倍率");
                candy_changed |= style::number(ui, &mut shared.config.candy.boost_multiply, 0.1, 48.0);
                ui.label("倍");
                ui.label("かけら倍率");
                candy_changed |= style::number(ui, &mut shared.config.candy.boost_shard, 0.1, 48.0);
                ui.label("倍");
                if candy_changed {
                    shared.save_config();
                }
            });
        }
        if self.mode == Mode::CleaningDetail {
            ui.add_space(5.0);
            let detail = match self.detail_seed.as_ref().or(self.detail_pokemon.as_ref()) {
                Some(x) => format!("詳細({x})"),
                None => "詳細".to_string(),
            };
            if let Some(t) = style::tab_list(ui, &["サマリー情報".to_string(), detail], self.detail_tab) {
                self.detail_tab = t;
            }
        }

        // 設定・ボックス・厳選テーブルが変わったら概算し直す(本家は自動で再計算する)
        let key = simulate_key(shared, self.mode);
        if self.simulate_job.is_none() && self.simulate_key != Some(key) {
            self.simulate_key = Some(key);
            if shared.box_file.list.is_empty() {
                self.results.clear();
            } else {
                let mut config = shared.sim_config();
                if self.mode == Mode::CandyBoost {
                    config.simulation.fix = false;
                }
                config.cleaning = self.mode.cleaning();
                config.pure_mint = self.mode == Mode::PureMint;
                let list = shared.box_file.list.clone();
                let table = shared.usable_evaluate_table().cloned();
                self.simulate_job = Some(Job::spawn(ui.ctx(), move |p| {
                    p.set(0.0, "ボックスを概算しています…");
                    simulate_box(&config, &list, table.as_ref(), true)
                }));
            }
        }
        if let Some(job) = &self.simulate_job {
            job.show_progress(ui);
        }
        if !self.error.is_empty() {
            ui.colored_label(ui.visuals().error_fg_color, &self.error);
        }
        ui.add_space(5.0);

        let setting = ListSetting::load(shared);
        // ボックス整理(詳細)のサマリー情報(本家は一覧の代わりに出す)
        let show_list = self.mode != Mode::CleaningDetail || self.detail_tab == 1;
        let rows = if show_list { self.sorted_rows(shared) } else { Vec::new() };
        // ページ分け(本家 sortable-table の pager)
        let page_max = setting.page_unit().map(|u| rows.len().div_ceil(u).max(1));
        if let Some(max) = page_max {
            self.page = self.page.min(max - 1);
        }

        // 下段: ページ送り・アメブサマリ・追加・TSV
        egui::Panel::bottom("box_actions").frame(egui::Frame::new().inner_margin(egui::Margin { top: 6, ..Default::default() })).show(ui, |ui| {
            if let Some(max) = page_max.filter(|_| show_list) {
                self.pager(ui, max);
                ui.add_space(4.0);
            }
            if self.mode == Mode::CandyBoost {
                candy_boost_summary_ui(ui, shared);
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                if style::form_button(ui, "ポケモン新規追加", style::ButtonKind::Execute).clicked() {
                    self.edit = Some(PokemonEdit::new(None, None).with_env(edit_env(shared)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if style::form_button(ui, "TSVインポート/エクスポート", style::ButtonKind::Normal).clicked() {
                        self.import_open = true;
                    }
                });
            });
        });

        let rows = match setting.page_unit() {
            Some(u) => rows.into_iter().skip(u * self.page).take(u).collect(),
            None => rows,
        };
        if show_list {
            self.table(ui, shared, &setting, rows);
        } else if self.simulate_job.is_none() {
            self.summary(ui);
        }
        self.import_window(ui.ctx(), shared);
        if let Some(d) = &mut self.detail
            && !d.ui(ui.ctx(), &shared.sim_config(), shared.usable_evaluate_table())
        {
            self.detail = None;
        }
        self.confirm_delete_window(ui.ctx(), shared);

        if let Some(edit) = &mut self.edit {
            match edit.ui(ui.ctx()) {
                EditResult::None => {}
                EditResult::Cancel => self.edit = None,
                EditResult::Save(index, pokemon) => {
                    // 本家 PokemonBox.post: 挿入先No があればその位置へ(編集中のものは元の位置から外して入れる)
                    let insert_to = edit.insert_to;
                    let again = edit.continue_next;
                    let candy = edit.candy_change();
                    let list = &mut shared.box_file.list;
                    let mut new_index = index.filter(|i| *i < list.len()).unwrap_or(list.len());
                    if let Some(to) = insert_to {
                        new_index = to.saturating_sub(1).min(list.len());
                    }
                    match index {
                        Some(i) if i < list.len() => {
                            list.remove(i);
                            let at = new_index.min(list.len());
                            list.insert(at, *pokemon);
                            shift_set_on_move(&mut self.selected, i, at);
                            shift_set_on_move(&mut self.delete_pending, i, at);
                        }
                        _ => {
                            let at = new_index.min(list.len());
                            list.insert(at, *pokemon);
                            shift_set_on_insert(&mut self.selected, at);
                            shift_set_on_insert(&mut self.delete_pending, at);
                        }
                    }
                    if let Some((seed, v)) = candy {
                        shared.config.candy.bag.insert(seed, v);
                        shared.save_config();
                    }
                    shared.save_box();
                    self.clear_results();
                    // 入力アシストの Enter は、保存して続けて新規登録する
                    self.edit = again.then(|| PokemonEdit::new(None, None).with_env(edit_env(shared)));
                }
            }
        }
        self.show_filter_popup(ui.ctx());
    }

    /// 本家 sortable-table の pager(Prev 1 2 3 … Next)
    fn pager(&mut self, ui: &mut egui::Ui, max: usize) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            if ui.add(egui::Button::new("‹ Prev").frame(false)).clicked() {
                self.page = self.page.saturating_sub(1);
            }
            for p in 0..max {
                let text = egui::RichText::new((p + 1).to_string());
                let text = if p == self.page { text.strong().color(egui::Color32::WHITE) } else { text };
                let button = egui::Button::new(text).min_size(egui::vec2(26.0, 22.0)).fill(if p == self.page { style::primary() } else { egui::Color32::TRANSPARENT });
                if ui.add(button).clicked() {
                    self.page = p;
                }
            }
            if ui.add(egui::Button::new("Next ›").frame(false)).clicked() {
                self.page = (self.page + 1).min(max - 1);
            }
        });
    }

    fn poll_jobs(&mut self, shared: &mut Shared) {
        if let Some(job) = &mut self.simulate_job
            && let Some(r) = job.poll()
        {
            self.simulate_job = None;
            match r {
                Ok(list) => {
                    self.results = vec![None; shared.box_file.list.len()];
                    for r in list {
                        if r.pokemon.bag_over_operation {
                            continue;
                        }
                        if let Some(i) = r.pokemon.box_index()
                            && let Some(slot) = self.results.get_mut(i)
                            && slot.as_ref().is_none_or(|x| x.pokemon.score < r.pokemon.score)
                        {
                            *slot = Some(r);
                        }
                    }
                    self.error.clear();
                }
                Err(e) => self.error = e,
            }
        }
    }

    /// キーワード・列フィルタで絞り込み、並べ替えたボックス位置の一覧
    fn sorted_rows(&self, shared: &Shared) -> Vec<usize> {
        let m = master();
        let query = self.search.trim().to_string();
        let result = |i: usize| self.results.get(i).and_then(|r| r.as_ref());
        let mut rows: Vec<usize> = (0..shared.box_file.list.len())
            .filter(|&i| {
                let p = &shared.box_file.list[i];
                if let Some((min, max)) = self.lv_filter
                    && !(p.lv >= min as f64 && p.lv <= max as f64)
                {
                    return false;
                }
                if !self.berry_filter.is_empty()
                    && !base_of(p, result(i)).is_some_and(|b| self.berry_filter.contains(&m.berries[b.berry].name))
                {
                    return false;
                }
                if self.mode != Mode::CleaningDetail {
                    return query.is_empty() || keyword_match(p, &query);
                }
                // ボックス整理(詳細)はキーワードではなく、サマリー情報で選んだポケモン・種ポケで絞り込む
                match (&self.detail_seed, &self.detail_pokemon) {
                    (Some(seed), _) => result(i).and_then(result_seed).is_some_and(|s| s == seed),
                    (None, Some(name)) => result(i).is_some_and(|r| r.pokemon.after_list.contains(name)),
                    (None, None) => true,
                }
            })
            .collect();
        let sort = sort_info(shared);
        if !sort.is_empty() {
            let keys: Vec<Vec<SortValue>> = rows.iter().map(|&i| sort.iter().map(|(k, _)| self.sort_value(shared, i, k)).collect()).collect();
            // 本家と同じく安定ソート(同じ値は元の順のまま)
            let mut order: Vec<usize> = (0..rows.len()).collect();
            order.sort_by(|&a, &b| {
                for (n, (_, dir)) in sort.iter().enumerate() {
                    if keys[a][n] > keys[b][n] {
                        return if *dir > 0 { Ordering::Greater } else { Ordering::Less };
                    }
                    if keys[a][n] < keys[b][n] {
                        return if *dir > 0 { Ordering::Less } else { Ordering::Greater };
                    }
                }
                Ordering::Equal
            });
            rows = order.into_iter().map(|n| rows[n]).collect();
        }
        rows
    }

    fn table(&mut self, ui: &mut egui::Ui, shared: &mut Shared, setting: &ListSetting, rows: Vec<usize>) {
        let m = master();
        let mut sort = sort_info(shared);
        let selectable: Vec<usize> = rows.iter().copied().filter(|&i| !shared.box_file.list[i].favorite).collect();
        let levels = shared.config.select_evaluate.enabled_levels();
        let all = Col::all(setting, &levels, self.mode);
        let mut order = column_order(ui.ctx(), &all);
        // 本家 sortable-table の hiddenColumn: 見出しの右クリックで列を隠す(操作列は隠せない)
        let hidden = hidden_columns(ui.ctx());
        let hidden_titles: Vec<(String, String)> = order
            .iter()
            .filter(|c| **c != Col::Op && hidden.contains(&c.key()))
            .map(|c| (c.key(), c.title(setting).replace('\n', "")))
            .collect();
        let columns: Vec<Col> = order.iter().copied().filter(|c| *c == Col::Op || !hidden.contains(&c.key())).collect();
        // 表は列の幅を位置ごとに覚えるので、並びが変わったら別の表として作り直し、
        // 測っておいた各列の幅を最初の幅として渡す
        let mut widths = column_widths(ui.ctx());
        let order_salt: Vec<String> = columns.iter().map(|c| c.key()).collect();
        let tall_header = columns.iter().any(|c| c.tall_header(setting));
        let has_eval = columns.iter().any(|c| matches!(c, Col::Eval(..) | Col::EvalAvg(..)));
        let has_hit = columns.contains(&Col::HitCheck);
        // 本家: 絞り込みが無く、並び順が「No」だけ(または並べ替え無し)のときだけ上下に動かせる
        let movable_dir: Option<i32> = (self.search.trim().is_empty()
            && self.lv_filter.is_none()
            && self.berry_filter.is_empty()
            && self.detail_seed.is_none()
            && self.detail_pokemon.is_none()
            && (sort.is_empty() || (sort.len() == 1 && sort[0].0 == Col::Index.key())))
        .then(|| sort.first().map_or(1, |s| s.1 as i32));
        let shiny_lock = setting.cleaning.shiny_lock;
        let pure_mint = self.mode == Mode::PureMint;
        // 行の高さ: 厳選の列は進化先名と値の2段(全進化先を出すときは進化先の数だけ)
        let heights: Vec<f32> = rows
            .iter()
            .map(|&i| {
                let result = self.results.get(i).and_then(|r| r.as_ref());
                // 整理備考は項目の数だけ
                let hit = if has_hit {
                    let p = &shared.box_file.list[i];
                    let n = p.favorite as usize + (p.shiny && shiny_lock) as usize + result.map_or(0, |r| r.hit_check_list.len());
                    n as f32 * 22.0 + 4.0
                } else {
                    0.0
                };
                let eval = if !has_eval {
                    26.0
                } else if !setting.select_detail {
                    // まっしろミントは差分の段が増える
                    if pure_mint { 50.0 } else { 36.0 }
                } else {
                    let n = result.map_or(1, |r| m.pokemon[r.pokemon.base].after_list.len().max(1));
                    (n as f32 * 18.0 + 6.0).max(26.0)
                };
                eval.max(hit)
            })
            .collect();

        // 本家 sortable-table の fixColumn: 左の列は固定し、残りの列だけ横にスクロールする。
        // egui の表には列の固定が無いので、左右2つの表を並べて縦のスクロール位置を揃える
        let fixed = fixed_count(&columns, if setting.fix_score { 9 } else { 3 });
        let mut left = vec![Col::Op];
        left.extend_from_slice(&columns[..fixed]);
        let scrolled = &columns[fixed..];

        let sort_mark = |key: &str| match sort.iter().position(|(k, _)| k == key) {
            // 並べ替え中の列には ▲(昇順)/▼(降順) と、条件が複数なら優先順を付ける
            Some(n) => {
                let arrow = if sort[n].1 > 0 { "▲" } else { "▼" };
                if sort.len() > 1 { format!("{arrow}{}", n + 1) } else { arrow.to_string() }
            }
            None => String::new(),
        };
        let selected = &self.selected;
        let delete_pending = &self.delete_pending;
        let lv_pending = &self.lv_pending;
        let results = &self.results;
        let cleaning = self.mode.cleaning();
        // 本家はボックス整理でお気に入りの星が増える
        let op_width = if cleaning { 106.0 } else { 86.0 };
        let list = &shared.box_file.list;
        let config = &shared.config;
        // 同じ個体かもしれないポケモンは、行の背景色を変える
        let duplicate = super::screenshot_import_view::box_duplicate_list(list);
        let duplicate_color = egui::Color32::from_rgba_unmultiplied(255, 190, 0, 55);

        let header_cell = |ui: &mut egui::Ui, col: Col| -> Vec<TableEvent> {
            let mut ev = Vec::new();
            let key = col.key();
            if col == Col::Op {
                // 並べ替えのクリックはマス全体で受け、上に置く全選択のチェックボックスを優先する
                let r = ui
                    .interact(ui.max_rect(), egui::Id::new(("box_sort", &key)), egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("この列でソートするとPTシミュへの固定/除外でソートできます。");
                if r.clicked() {
                    ev.push(TableEvent::Sort(key.clone(), ui.input(|i| i.modifiers.shift)));
                }
                // 表示中の行(お気に入りを除く)をまとめて選ぶ。本家にはない
                let n = selectable.iter().filter(|i| selected.contains(i)).count();
                let mut all = n > 0 && n == selectable.len();
                let checkbox = egui::Checkbox::without_text(&mut all).indeterminate(n > 0 && n < selectable.len());
                if ui.add_enabled(!selectable.is_empty(), checkbox).on_hover_text("表示中のポケモンをすべて選択/解除").clicked() {
                    ev.push(TableEvent::SelectAll(n < selectable.len()));
                }
                ui.add(egui::Label::new(egui::RichText::new(sort_mark(&key)).strong()).selectable(false));
                return ev;
            }
            let title = col.title(setting);
            let mark = sort_mark(&key);
            let filter_col = match col {
                Col::Lv => Some(FilterCol::Lv),
                Col::Base(2) => Some(FilterCol::Berry),
                _ => None,
            };
            // 文字の横の空いたところも含めて、見出しのマス全体をクリック・ドラッグできるようにする。
            // フィルタボタンが後からクリックを優先して受け取れるよう、先に interact を登録する
            let rect = ui.max_rect();
            let mut r = ui.interact(rect, egui::Id::new(("box_sort", &key)), egui::Sense::click_and_drag());
            if let Col::FoodNum(n) = col {
                ui.vertical(|ui| {
                    food_icon::food_icon(ui, &m.foods[n].name, 20.0);
                    ui.add(egui::Label::new(egui::RichText::new(mark.clone()).strong()).selectable(false));
                });
            } else if let Some(fc) = filter_col {
                let active = match fc {
                    FilterCol::Lv => self.lv_filter.is_some(),
                    FilterCol::Berry => !self.berry_filter.is_empty(),
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.add(egui::Label::new(egui::RichText::new(format!("{title}{mark}")).strong()).selectable(false));
                    let btn = filter_icon_button(ui, active, &title.replace('\n', ""));
                    if btn.clicked() {
                        ev.push(TableEvent::OpenFilter(fc, btn.rect.left_bottom()));
                    }
                });
            } else {
                // 2行の見出しは、切り詰める設定だと1行目の後ろが「…」になる
                ui.add(egui::Label::new(egui::RichText::new(format!("{title}{mark}")).strong()).selectable(false).extend());
            }
            r = if r.dragged() { r.on_hover_cursor(egui::CursorIcon::Grabbing) } else { r.on_hover_cursor(egui::CursorIcon::PointingHand) };
            if let Some(help) = detail_help(&title) {
                r = r.on_hover_text(help);
            }
            let order_hint = if col.sort_descending_first() { "降順→昇順→解除" } else { "昇順→降順→解除" };
            r = r.on_hover_text(format!("クリックで並べ替え({order_hint})\nShift+クリックで条件を追加\nドラッグで列を入れ替え\n区切り線をダブルクリックで幅を自動調整"));
            let on_resize_border = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| (p.x - rect.right()).abs() <= 4.0);
            if r.clicked() && !on_resize_border {
                ev.push(TableEvent::Sort(key.clone(), ui.input(|i| i.modifiers.shift)));
            }
            r.context_menu(|ui| {
                if ui.button("この列を非表示").clicked() {
                    ev.push(TableEvent::Hide(key.clone()));
                    ui.close();
                }
                if ui.button("列の並びを最初に戻す").clicked() {
                    ev.push(TableEvent::ResetOrder);
                    ui.close();
                }
                if !hidden_titles.is_empty() {
                    ui.separator();
                    for (k, t) in &hidden_titles {
                        if ui.button(format!("「{t}」を表示")).clicked() {
                            ev.push(TableEvent::Show(Some(k.clone())));
                            ui.close();
                        }
                    }
                    if ui.button("非表示の列をすべて表示").clicked() {
                        ev.push(TableEvent::Show(None));
                        ui.close();
                    }
                }
            });

            // ドラッグ中は列名をマウスの横に出す
            r.dnd_set_drag_payload(col);
            if r.dragged()
                && let Some(pos) = ui.ctx().pointer_interact_pos()
            {
                let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("box_col_drag")));
                let galley = painter.layout_no_wrap(title.replace('\n', ""), egui::TextStyle::Body.resolve(ui.style()), ui.visuals().strong_text_color());
                let text_rect = egui::Rect::from_min_size(pos + egui::vec2(12.0, 8.0), galley.size()).expand(4.0);
                painter.rect_filled(text_rect, 4.0, ui.visuals().selection.bg_fill);
                painter.galley(text_rect.min + egui::vec2(4.0, 4.0), galley, ui.visuals().strong_text_color());
            }
            // 落とす先: マスの右半分なら後ろ、左半分なら前に入れる線を出す
            if let Some(pos) = ui.ctx().pointer_interact_pos()
                && rect.contains(pos)
                && let Some(src) = egui::DragAndDrop::payload::<Col>(ui.ctx())
                && *src != col
            {
                let after = pos.x > rect.center().x;
                let x = if after { rect.right() } else { rect.left() };
                ui.painter().with_clip_rect(rect.expand(4.0)).vline(x, rect.y_range(), egui::Stroke::new(3.0, ui.visuals().selection.stroke.color));
                if ui.input(|i| i.pointer.any_released())
                    && let Some(src) = egui::DragAndDrop::take_payload::<Col>(ui.ctx())
                {
                    ev.push(TableEvent::Move(*src, col, after));
                }
            }
            ev
        };

        let body_cell = |ui: &mut egui::Ui, col: Col, i: usize, result: Option<&BoxResult>, require: Option<&RequireInfo>| -> Option<TableEvent> {
            let p = &list[i];
            match col {
                Col::Op => {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let mut checked = selected.contains(&i);
                    if ui.add_enabled(!p.favorite, egui::Checkbox::without_text(&mut checked)).clicked() {
                        return Some(TableEvent::Toggle(i));
                    }
                    if icon_button(ui, Icon::Edit, egui::Color32::from_gray(0x88)).on_hover_text("編集").clicked() {
                        return Some(TableEvent::Action(RowAction::Edit(i)));
                    }
                    let delete_color = if p.favorite { egui::Color32::from_gray(0xcc) } else { egui::Color32::from_gray(0x88) };
                    if icon_button(ui, Icon::Delete, delete_color).on_hover_text("削除").clicked() && !p.favorite {
                        return Some(TableEvent::Action(RowAction::Delete(i)));
                    }
                    if let Some(dir) = movable_dir {
                        // 上下の矢印(本家 PokemonBox.move)
                        for up in [true, false] {
                            let (rect, r) = ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::click());
                            let color = if r.hovered() { egui::Color32::from_gray(0x55) } else { egui::Color32::from_gray(0x88) };
                            let c = rect.center();
                            let pts = if up {
                                vec![c + egui::vec2(-6.0, 3.0), c + egui::vec2(0.0, -4.0), c + egui::vec2(6.0, 3.0)]
                            } else {
                                vec![c + egui::vec2(-6.0, -3.0), c + egui::vec2(0.0, 4.0), c + egui::vec2(6.0, -3.0)]
                            };
                            ui.painter().add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));
                            if r.on_hover_text(if up { "上へ" } else { "下へ" }).clicked() {
                                return Some(TableEvent::Action(RowAction::Move(i, if up { -dir } else { dir })));
                            }
                        }
                    }
                    let (icon, color) = match p.fix {
                        Some(1.0) => (Icon::Fix, egui::Color32::from_rgb(0x66, 0xcc, 0x44)),
                        Some(-1.0) => (Icon::Exclude, egui::Color32::from_rgb(0xee, 0x44, 0x00)),
                        _ => (Icon::Fix, egui::Color32::from_gray(0x88)),
                    };
                    let r = icon_button(ui, icon, color).on_hover_text("チームのシミュレーションで固定・除外する設定\nクリックで 固定→除外→解除、右クリックで解除");
                    if r.clicked() {
                        return Some(TableEvent::Action(RowAction::Fix(i, None)));
                    }
                    if r.secondary_clicked() {
                        return Some(TableEvent::Action(RowAction::Fix(i, Some(None))));
                    }
                    if cleaning {
                        let color = if p.favorite { egui::Color32::from_rgb(0xff, 0xd7, 0x00) } else { egui::Color32::from_gray(0x88) };
                        if icon_button(ui, Icon::Star, color).on_hover_text("お気に入り").clicked() {
                            return Some(TableEvent::Action(RowAction::Favorite(i)));
                        }
                    }
                }
                Col::SeedNo => {
                    if let Some(b) = base_of(p, result).and_then(seed_of) {
                        ui.label(b.no.to_string());
                    }
                }
                Col::PokemonNo => {
                    if let Some(b) = base_of(p, result) {
                        ui.label(b.no.to_string());
                    }
                }
                Col::HitCheck => hit_check_cell(ui, p, result, shiny_lock),
                Col::Index => {
                    ui.label(format!("{}", i + 1));
                }
                Col::Name => name_cell(ui, p, result, setting.memo),
                Col::Memo => {
                    ui.label(egui::RichText::new(p.memo.clone().unwrap_or_default()).size(11.0));
                }
                Col::Lv => {
                    let pending = lv_pending.get(&i).copied();
                    let shown = pending.unwrap_or(p.lv);
                    let event = style::lv_stepper(ui, shown, |ui| {
                        match result {
                            // 本家 LvLabel: 仮定計算で上がったときは「元のLv→Lv」
                            Some(r) if pending.is_none() && r.pokemon.lv != p.lv => {
                                ui.label(egui::RichText::new(format!("{}→", fmt_js_num(p.lv))).size(10.0));
                                ui.label(fmt_js_num(r.pokemon.lv));
                            }
                            _ => {
                                match pending {
                                    Some(v) => ui.label(style::lv_pending_text(ui, v, p.lv)),
                                    None => ui.label(fmt_js_num(p.lv)),
                                };
                            }
                        }
                    })
                    .map(|next| TableEvent::Lv(i, next));
                    if let Some(e) = event {
                        return Some(e);
                    }
                }
                Col::SkillLv => {
                    // 本家 SkillLvLabel: 元のスキルLv(未入力は薄く)と、補正後のスキルLv
                    if let Some(r) = result {
                        let sim = &r.pokemon;
                        let base = sim.base();
                        let input = p.skill_lv.filter(|v| *v != 0.0);
                        let original = match input {
                            Some(v) => v,
                            None => {
                                let names = sim.sub_skill_names();
                                let has = |n: &str| names.contains(&Some(n));
                                let mut lv = base.evolve_lv as f64;
                                if has("スキルレベルアップM") {
                                    lv += 2.0;
                                }
                                if has("スキルレベルアップS") {
                                    lv += 1.0;
                                }
                                lv.min(master().pokemon_skill(base).max_lv() as f64)
                            }
                        };
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let mut t = egui::RichText::new(fmt_js_num(original)).strong();
                            if p.skill_lv.is_none() {
                                t = t.color(egui::Color32::from_gray(0xaa));
                            }
                            ui.label(t);
                            if original < sim.fixed_skill_lv {
                                ui.label(egui::RichText::new("→").size(10.0));
                                ui.label(egui::RichText::new(fmt_js_num(sim.fixed_skill_lv)).strong());
                            }
                        });
                    }
                }
                Col::Food => food_icon::food_list(ui, p),
                Col::Sub(slot) => {
                    let name = p.sub_skill_list.get(slot)?;
                    sub_skill_label(ui, name, slot, p, result, setting.sub_skill_short);
                }
                Col::Nature => nature_label(ui, &p.nature),
                Col::Score => {
                    if let Some(r) = result {
                        ui.label(fmt_fixed(r.pokemon.score, 1));
                    }
                }
                Col::Eval(k, lv, value) => {
                    if let Some(after) = eval_cell(ui, result, k, lv, value, setting.select_detail, pure_mint)
                        && let EvalLv::Lv(lv) = lv
                    {
                        return Some(TableEvent::Detail(i, after, lv));
                    }
                }
                Col::EvalAvg(k, geometric) => {
                    let levels = config.select_evaluate.enabled_levels();
                    let rows = eval_avg_rows(result, k, &levels, geometric, setting.select_detail);
                    eval_rows_ui(ui, rows, EVAL_KINDS[k].0, false, false, setting.select_detail, pure_mint);
                }
                Col::Candy(0) => {
                    if let Some(b) = m.pokemon(&p.name) {
                        let mut v = config.candy.bag.get(&b.candy_name).copied();
                        if style::opt_number(ui, &format!("box_candy_{i}"), &mut v, false, 50.0, "") {
                            return Some(TableEvent::Cell(CellEdit::Candy(b.candy_name.clone(), v)));
                        }
                    }
                }
                Col::Candy(1) => {
                    let mut v = p.training;
                    if style::opt_number(ui, &format!("box_training_{i}"), &mut v, false, 50.0, "") {
                        return Some(TableEvent::Cell(CellEdit::Training(i, v)));
                    }
                }
                Col::Candy(2) => {
                    let mut v = p.next_exp;
                    if style::opt_number(ui, &format!("box_next_exp_{i}"), &mut v, false, 50.0, "") {
                        return Some(TableEvent::Cell(CellEdit::NextExp(i, v)));
                    }
                }
                Col::Candy(n) => {
                    if let Some(v) = require.and_then(|r| require_value(r, n)) {
                        right(ui, fmt_fixed(v, 0));
                    }
                }
                Col::Base(n) => {
                    let b = m.pokemon(&p.name)?;
                    match n {
                        0 => {
                            ui.label(b.no.to_string());
                        }
                        1 => {
                            let list = result.map_or(&b.after_list, |r| &r.pokemon.after_list);
                            let text = match list.len() {
                                0 => String::new(),
                                1 => short_pokemon_name(&list[0]),
                                _ => format!("{}等", short_pokemon_name(&list[0])),
                            };
                            ui.label(egui::RichText::new(text).size(11.0)).on_hover_text(list.join("、"));
                        }
                        2 => {
                            ui.label(&m.berries[b.berry].name);
                        }
                        _ => {
                            ui.label(&m.pokemon_skill(b).name);
                        }
                    }
                }
                Col::SleepTime => {
                    let active = p.sleep_time.and_then(|v| [2000.0, 1000.0, 500.0, 200.0].into_iter().find(|&t| v >= t));
                    return ui
                        .horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            for (val, label) in [(200.0, "200"), (500.0, "500"), (1000.0, "1000"), (2000.0, "2000")] {
                                let is_selected = active == Some(val);
                                let text = if is_selected {
                                    egui::RichText::new(label).size(11.0).strong().color(egui::Color32::WHITE)
                                } else {
                                    egui::RichText::new(label).size(11.0)
                                };
                                let btn = egui::Button::new(text)
                                    .min_size(egui::vec2(0.0, 18.0))
                                    .fill(if is_selected { style::primary() } else { ui.visuals().widgets.inactive.weak_bg_fill });
                                let r = ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand);
                                let tip = match p.sleep_time {
                                    Some(v) => format!("現在: {}時間\nクリックで {}時間 に設定（選択中を再クリックで解除）", fmt_js_num(v), label),
                                    None => format!("クリックで {}時間 に設定", label),
                                };
                                if r.on_hover_text(tip).clicked() {
                                    let next = if is_selected { None } else { Some(val) };
                                    return Some(TableEvent::Cell(CellEdit::SleepTime(i, next)));
                                }
                            }
                            None
                        })
                        .inner;
                }
                Col::FoodNum(n) => {
                    if let Some(r) = result {
                        right(ui, fmt_fixed(r.pokemon.food_count.get(n).copied().unwrap_or(0.0), 1));
                    }
                }
                Col::Detail(n) => {
                    let (_, _, fmt, get) = DETAIL_COLUMNS[n];
                    if let Some(r) = result {
                        right(ui, fmt_value(get(&r.pokemon), fmt));
                    }
                }
            }
            None
        };

        let mut events: Vec<TableEvent> = Vec::new();
        let hover = self.hover_row;
        let mut new_hover = None;
        let offset = self.scroll_offset;
        // 右の表は下に横スクロールバーの分だけ低くなる。左の表も同じ高さにしないと、一番下までスクロールしたとき左右で行がずれる
        let body_height = (ui.available_height() - ui.spacing().scroll.allocated_width()).max(0.0);
        let width_epoch = self.width_epoch;
        // 1つの表を描き、縦のスクロール位置を返す。last は右側(残りの幅を埋め、縦のスクロールバーを出す)
        let mut draw = |ui: &mut egui::Ui, salt: &str, cols: &[Col], last: bool| -> f32 {
            let border_spacing_x = ui.spacing().item_spacing.x;
            let mut table = TableBuilder::new(ui)
                .id_salt((salt, &order_salt, width_epoch))
                .striped(true)
                .resizable(true)
                .sense(egui::Sense::click())
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .vertical_scroll_offset(offset)
                .max_scroll_height(body_height)
                .scroll_bar_visibility(if last { egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded } else { egui::scroll_area::ScrollBarVisibility::AlwaysHidden });
            for &c in cols {
                // 本家と同じく先頭は選択・編集・削除・固定/除外の列
                // 中身が行より高くても行を広げない(広げると左右の表で行がずれる)
                table = table.column((if c == Col::Op { Column::exact(op_width).resizable(false) } else { c.width(widths.get(&c.key()).copied(), setting) }).clip(true));
            }
            if last {
                table = table.column(Column::remainder().clip(true));
            }
            let mut col_boundaries: Vec<(Col, f32)> = Vec::new();
            let mut header_top: Option<f32> = None;
            let out = table
                .header(if tall_header { 40.0 } else { 22.0 }, |mut header| {
                    for &col in cols {
                        // header.col が返すのは中身の大きさなので、マスの幅はマスの中で測る
                        let mut cell_width = None;
                        header.col(|ui| {
                            let r = ui.max_rect();
                            header_top.get_or_insert(r.top());
                            cell_width = Some(r.width());
                            if col != Col::Op {
                                col_boundaries.push((col, r.right()));
                            }
                            events.extend(header_cell(ui, col));
                        });
                        if let Some(w) = cell_width
                            && col != Col::Op
                        {
                            events.push(TableEvent::Width(col.key(), w));
                        }
                    }
                    if last {
                        header.col(|_| {});
                    }
                })
                .body(|body| {
                    body.heterogeneous_rows(heights.iter().copied(), |mut row| {
                        let n = row.index();
                        let i = rows[n];
                        let result = results.get(i).and_then(|r| r.as_ref());
                        let require = setting.candy.then(|| calc_require_info(&list[i], result.and_then(|r| r.pokemon.nature).map(|n| &m.natures[n]), &config.candy));
                        row.set_selected(selected.contains(&i));
                        // もう片方の表でマウスが乗っている行も強調する
                        if hover == Some(n) {
                            row.set_hovered(true);
                        }
                        let is_duplicate = duplicate.get(i).copied().unwrap_or(false);
                        let paint = |ui: &egui::Ui| {
                            if is_duplicate {
                                let spacing = ui.spacing().item_spacing;
                                ui.painter().rect_filled(ui.max_rect().expand2(spacing / 2.0), 0.0, duplicate_color);
                            }
                        };
                        let is_delete_pending = delete_pending.contains(&i);
                        let paint_delete_pending = |ui: &mut egui::Ui| {
                            if is_delete_pending {
                                let spacing = ui.spacing().item_spacing;
                                let rect = ui.max_rect().expand2(spacing / 2.0);
                                let color = style::shortage().gamma_multiply(0.85);
                                ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.5, color));
                            }
                        };
                        for &col in cols {
                            row.col(|ui| {
                                paint(ui);
                                events.extend(body_cell(ui, col, i, result, require.as_ref()));
                                paint_delete_pending(ui);
                            });
                        }
                        if last {
                            row.col(|ui| {
                                paint(ui);
                                paint_delete_pending(ui);
                            });
                        }
                        let r = row.response();
                        if r.hovered() {
                            new_hover = Some(n);
                        }
                        // 行のクリックで選択を切り替える(本家 clickRow)
                        if r.clicked() && !list[i].favorite {
                            events.push(TableEvent::Toggle(i));
                        }
                    });
                });
            if ui.input(|i| i.pointer.button_double_clicked(egui::PointerButton::Primary))
                && let Some(pos) = ui.input(|i| i.pointer.interact_pos())
                && let Some(top) = header_top
                && pos.y >= top
                && pos.y <= out.inner_rect.bottom()
            {
                let half_gap = border_spacing_x * 0.5;
                if let Some(&(col, _)) = col_boundaries.iter().find(|&&(_, right)| (pos.x - (right + half_gap)).abs() <= 5.0) {
                    events.push(TableEvent::AutoFit(col));
                }
            }
            out.state.offset.y
        };

        // 文字の上をクリックしても行を選べるよう、文字の選択はしない
        ui.style_mut().interaction.selectable_labels = false;
        // 表の列の間隔(文字と罫線の間)は元の値に戻す
        let spacing_x = ui.spacing().item_spacing.x;
        let (left_offset, right_offset) = ui
            .horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let l = ui
                    .vertical(|ui| {
                        ui.spacing_mut().item_spacing.x = spacing_x;
                        draw(ui, "box_table_left", &left, false)
                    })
                    .inner;
                // 左の表の最後の列の罫線は、表の幅より少し右に引かれる。右の表の文字が罫線に掛からないよう間を空ける
                ui.add_space(spacing_x + 5.0);
                // 列が画面に収まらないときは横にスクロールする
                let r = egui::ScrollArea::horizontal()
                    .id_salt("box_table_right_scroll")
                    // 行が少なくても横スクロールバーを領域の下端に置く
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.x = spacing_x;
                            draw(ui, "box_table_right", scrolled, true)
                        })
                        .inner
                    })
                    .inner;
                (l, r)
            })
            .inner;
        // 動かした方の表に合わせる(もう片方は次の描画で追いつく)
        let new_offset = if right_offset != offset { right_offset } else { left_offset };
        if new_offset != offset || new_hover != self.hover_row {
            ui.ctx().request_repaint();
        }
        self.scroll_offset = new_offset;
        self.hover_row = new_hover;

        let mut sort_changed = false;
        let mut moved: Option<(Col, Col, bool)> = None;
        let mut reset_order = false;
        let mut hidden_now = hidden.clone();
        let mut hidden_changed = false;
        let mut action: Option<RowAction> = None;
        let mut toggle_select: Option<usize> = None;
        let mut lv_change: Option<(usize, f64)> = None;
        let mut select_all: Option<bool> = None;
        let mut edits: Vec<CellEdit> = Vec::new();
        let mut open_detail = None;
        let mut open_filter = None;
        let mut auto_fit_cols: Vec<Col> = Vec::new();
        for e in events {
            match e {
                TableEvent::Sort(key, shift) => {
                    let desc_first = columns.iter().any(|c| c.key() == key && c.sort_descending_first());
                    toggle_sort(&mut sort, &key, shift, desc_first);
                    sort_changed = true;
                }
                TableEvent::Width(key, w) => {
                    widths.insert(key, w);
                }
                TableEvent::AutoFit(col) => auto_fit_cols.push(col),
                TableEvent::Move(src, dst, after) => moved = Some((src, dst, after)),
                TableEvent::ResetOrder => reset_order = true,
                TableEvent::Hide(key) => {
                    if !hidden_now.contains(&key) {
                        hidden_now.push(key.clone());
                        hidden_changed = true;
                    }
                    if key == "lv" {
                        self.lv_filter = None;
                    } else if key == "berryName" {
                        self.berry_filter.clear();
                    }
                }
                TableEvent::Show(key) => {
                    match key {
                        Some(k) => hidden_now.retain(|x| *x != k),
                        None => hidden_now.clear(),
                    }
                    hidden_changed = true;
                }
                TableEvent::SelectAll(v) => select_all = Some(v),
                TableEvent::Toggle(i) => toggle_select = Some(i),
                TableEvent::Lv(i, lv) => lv_change = Some((i, lv)),
                TableEvent::Action(a) => action = Some(a),
                TableEvent::Cell(c) => edits.push(c),
                TableEvent::Detail(i, after, lv) => open_detail = Some((i, after, lv)),
                TableEvent::OpenFilter(fc, pos) => open_filter = Some((fc, pos)),
            }
        }
        if let Some((fc, pos)) = open_filter {
            let same = matches!(
                (&self.filter_popup, fc),
                (Some(FilterPopup::Lv { .. }), FilterCol::Lv) | (Some(FilterPopup::Berry { .. }), FilterCol::Berry)
            );
            if same {
                self.filter_popup = None;
            } else {
                self.filter_popup = Some(match fc {
                    FilterCol::Lv => {
                        let (min, max) = self.lv_filter.unwrap_or((1, 100));
                        FilterPopup::Lv { min, max, pos }
                    }
                    FilterCol::Berry => FilterPopup::Berry { selected: self.berry_filter.clone(), pos },
                });
            }
        }
        // 本家 evaluate-result.vue の showSelectDetail: 食材は概算したポケモンの食材の並びの位置
        if let Some((i, after, lv)) = open_detail {
            let p = &shared.box_file.list[i];
            let result = self.results.get(i).and_then(|r| r.as_ref());
            let base = base_of(p, result);
            let food_index_list =
                p.food_list.iter().map(|f| base.and_then(|b| b.food_name_list.iter().position(|x| x == f)).unwrap_or(usize::MAX)).collect();
            let nature = result.and_then(|r| r.pokemon.nature).or_else(|| m.natures.iter().position(|n| n.name == p.nature));
            self.detail = Some(EvaluateDetail::new(&after, lv, food_index_list, p.sub_skill_list.clone(), nature));
        }

        if let Some((src, dst, after)) = moved {
            order.retain(|c| *c != src);
            if let Some(n) = order.iter().position(|c| *c == dst) {
                order.insert(if after { n + 1 } else { n }, src);
                set_column_order(ui.ctx(), Some(&order));
            }
        }
        if reset_order {
            set_column_order(ui.ctx(), None);
            widths.clear();
        }
        if hidden_changed {
            set_hidden_columns(ui.ctx(), hidden_now);
            widths.clear();
        }
        if !auto_fit_cols.is_empty() {
            for col in auto_fit_cols {
                let key = col.key();
                let mark = match sort.iter().position(|(k, _)| k == &key) {
                    Some(n) => {
                        let arrow = if sort[n].1 > 0 { "▲" } else { "▼" };
                        if sort.len() > 1 { format!("{arrow}{}", n + 1) } else { arrow.to_string() }
                    }
                    None => String::new(),
                };
                let w = auto_fit_column_width(ui, col, setting, &rows, shared, &self.results, &self.lv_pending, &mark, shiny_lock);
                widths.insert(key, w);
            }
            self.width_epoch = self.width_epoch.wrapping_add(1);
        }
        set_column_widths(ui.ctx(), widths);
        if sort_changed {
            set_sort_info(shared, &sort);
        }

        if !edits.is_empty() {
            let mut config_changed = false;
            let mut box_changed = false;
            for e in edits {
                match e {
                    // 本家は空欄を null で保存するが、計算上は 0 と同じ
                    CellEdit::Candy(name, v) => {
                        shared.config.candy.bag.insert(name, v.unwrap_or(0.0));
                        config_changed = true;
                    }
                    CellEdit::Training(i, v) => {
                        shared.box_file.list[i].training = v;
                        box_changed = true;
                    }
                    CellEdit::NextExp(i, v) => {
                        shared.box_file.list[i].next_exp = v;
                        box_changed = true;
                    }
                    CellEdit::SleepTime(i, v) => {
                        shared.box_file.list[i].sleep_time = v;
                        box_changed = true;
                    }
                }
            }
            if config_changed {
                shared.save_config();
            }
            if box_changed {
                shared.save_box();
            }
        }

        if let Some((i, lv)) = lv_change {
            if shared.box_file.list[i].lv == lv {
                self.lv_pending.remove(&i);
            } else {
                self.lv_pending.insert(i, lv);
            }
        }
        if let Some(i) = toggle_select
            && !self.selected.remove(&i)
        {
            self.selected.insert(i);
        }
        match select_all {
            Some(true) => self.selected.extend(&selectable),
            Some(false) => self.selected.retain(|i| !selectable.contains(i)),
            None => {}
        }
        match action {
            Some(RowAction::Edit(i)) => self.edit = Some(PokemonEdit::new(Some(i), Some(shared.box_file.list[i].clone())).with_env(edit_env(shared))),
            Some(RowAction::Delete(i)) => {
                let p = &shared.box_file.list[i];
                self.confirm_delete = Some((format!("{}(Lv{})を削除します。よろしいですか？", p.name, p.lv), vec![i]));
            }
            // 本家 toggleFix: 未設定 → 固定(1) → 除外(-1) → 未設定
            Some(RowAction::Fix(i, value)) => {
                let p = &mut shared.box_file.list[i];
                p.fix = value.unwrap_or(match p.fix {
                    None => Some(1.0),
                    Some(1.0) => Some(-1.0),
                    _ => None,
                });
                shared.save_box();
            }
            // 本家 toggleFavorite
            Some(RowAction::Move(i, delta)) => {
                let j = i as i64 + delta as i64;
                if j >= 0 && (j as usize) < shared.box_file.list.len() {
                    let j = j as usize;
                    let item = shared.box_file.list.remove(i);
                    shared.box_file.list.insert(j, item);
                    shift_set_on_move(&mut self.selected, i, j);
                    shift_set_on_move(&mut self.delete_pending, i, j);
                    shared.save_box();
                    self.clear_results();
                }
            }
            Some(RowAction::Favorite(i)) => {
                let p = &mut shared.box_file.list[i];
                p.favorite = !p.favorite;
                shared.save_box();
            }
            None => {}
        }
    }

    /// ボックス整理(詳細)のサマリー情報: 最終進化ポケモンごとの、ボックス内で進化先に持つポケモンの数
    fn summary(&mut self, ui: &mut egui::Ui) {
        struct Row {
            p: &'static Pokemon,
            seed: Option<&'static Pokemon>,
            num: usize,
            checked: bool,
        }
        const COLUMNS: [(&str, &str, f32); 10] = [
            ("seedNo", "種ポケ\n図鑑No", 60.0),
            ("seed", "種ポケ", 200.0),
            ("no", "図鑑No", 60.0),
            ("name", "名前", 230.0),
            ("berryName", "きのみ", 90.0),
            ("typeName", "タイプ", 80.0),
            ("specialty", "とくい", 70.0),
            ("num", "ボックス内\n候補数", 80.0),
            ("checklistChecked", "チェックリスト\n該当", 100.0),
            ("dummy", "", 230.0),
        ];
        let m = master();
        // ポケモンごとにボックス全体を見ず、概算結果を1回だけ集計する(本家と同じ)
        let mut count: HashMap<&str, (usize, bool)> = HashMap::new();
        for r in self.results.iter().flatten() {
            for name in &r.pokemon.after_list {
                let e = count.entry(name.as_str()).or_default();
                e.0 += 1;
                e.1 |= !r.hit_check_list.is_empty();
            }
        }
        let mut list: Vec<Row> = m
            .pokemon
            .iter()
            .filter(|p| p.is_last)
            .map(|p| {
                let (num, checked) = count.get(p.name.as_str()).copied().unwrap_or_default();
                Row { p, seed: seed_of(p), num, checked }
            })
            .collect();
        let sort_value = |r: &Row, key: &str| -> SortValue {
            let text = |v: &str| SortValue::Str(kana_sort_key(v));
            match key {
                "seedNo" => SortValue::Num(r.seed.map_or(0.0, |s| s.no as f64)),
                "seed" => text(r.p.seed.as_deref().unwrap_or("")),
                "no" => SortValue::Num(r.p.no as f64),
                "name" => text(&r.p.name),
                "berryName" => text(&m.berries[r.p.berry].name),
                "typeName" => text(&m.berries[r.p.berry].type_name),
                "specialty" => text(r.p.specialty.name()),
                "num" => SortValue::Num(r.num as f64),
                "checklistChecked" => SortValue::Num(r.checked as u8 as f64),
                _ => SortValue::Num(0.0),
            }
        };
        if !self.summary_sort.is_empty() {
            let sort = &self.summary_sort;
            list.sort_by(|a, b| {
                for (key, dir) in sort {
                    let (x, y) = (sort_value(a, key), sort_value(b, key));
                    let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
                    if o != Ordering::Equal {
                        return if *dir > 0 { o } else { o.reverse() };
                    }
                }
                Ordering::Equal
            });
        }

        let mut sort_click: Option<(String, bool)> = None;
        // (最終進化ポケモン, 種ポケ)。確認なら種ポケは None
        let mut pick: Option<(Option<String>, Option<String>)> = None;
        let mut table = TableBuilder::new(ui).id_salt("box_cleaning_summary").striped(true).cell_layout(egui::Layout::left_to_right(egui::Align::Center));
        for (_, _, w) in COLUMNS {
            table = table.column(Column::initial(w).at_least(30.0).clip(true));
        }
        table
            .column(Column::remainder())
            .header(40.0, |mut header| {
                for (key, title, _) in COLUMNS {
                    header.col(|ui| {
                        let mark = match self.summary_sort.iter().position(|(k, _)| k == key) {
                            Some(n) => {
                                let arrow = if self.summary_sort[n].1 > 0 { "▲" } else { "▼" };
                                if self.summary_sort.len() > 1 { format!("{arrow}{}", n + 1) } else { arrow.to_string() }
                            }
                            None => String::new(),
                        };
                        ui.add(egui::Label::new(egui::RichText::new(format!("{title}{mark}")).strong()).selectable(false).extend());
                        let r = ui.interact(ui.max_rect(), egui::Id::new(("box_summary_sort", key)), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if r.clicked() {
                            sort_click = Some((key.to_string(), ui.input(|i| i.modifiers.shift)));
                        }
                    });
                }
                header.col(|_| {});
            })
            .body(|body| {
                body.rows(30.0, list.len(), |mut row| {
                    let r = &list[row.index()];
                    row.col(|ui| {
                        right(ui, r.seed.map(|s| s.no.to_string()).unwrap_or_default());
                    });
                    row.col(|ui| {
                        ui.label(r.p.seed.as_deref().unwrap_or(""));
                    });
                    row.col(|ui| right(ui, r.p.no.to_string()));
                    row.col(|ui| {
                        ui.label(&r.p.name);
                    });
                    row.col(|ui| {
                        ui.label(&m.berries[r.p.berry].name);
                    });
                    row.col(|ui| {
                        ui.label(&m.berries[r.p.berry].type_name);
                    });
                    row.col(|ui| {
                        ui.label(r.p.specialty.name());
                    });
                    row.col(|ui| right(ui, r.num.to_string()));
                    row.col(|ui| {
                        if r.checked {
                            ui.label("◯");
                        }
                    });
                    row.col(|ui| {
                        if style::form_button(ui, "確認", style::ButtonKind::Normal).clicked() {
                            pick = Some((Some(r.p.name.clone()), None));
                        }
                        if style::form_button(ui, "種ポケで絞り込み", style::ButtonKind::Normal).clicked() {
                            pick = Some((None, r.p.seed.clone()));
                        }
                    });
                    row.col(|_| {});
                });
            });

        if let Some((key, shift)) = sort_click {
            let desc_first = matches!(key.as_str(), "num" | "checklistChecked");
            toggle_sort(&mut self.summary_sort, &key, shift, desc_first);
        }
        if let Some((pokemon, seed)) = pick {
            self.detail_pokemon = pokemon;
            self.detail_seed = seed;
            self.detail_tab = 1;
            self.page = 0;
        }
    }

    /// 削除の確認(本家は confirm)
    fn confirm_delete_window(&mut self, ctx: &egui::Context, shared: &mut Shared) {
        let Some((message, list)) = &self.confirm_delete else { return };
        let mut close = false;
        let mut ok = false;
        let r = egui::Modal::new(egui::Id::new("box_confirm_delete")).show(ctx, |ui| {
            ui.label(message.as_str());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if style::form_button(ui, "削除", style::ButtonKind::Important).clicked() {
                    ok = true;
                }
                if style::form_button(ui, "キャンセル", style::ButtonKind::Normal).clicked() {
                    close = true;
                }
            });
        });
        if ok {
            let mut list = list.clone();
            self.delete_indices(shared, &mut list);
            self.selected.clear();
        }
        if ok || close || r.should_close() {
            self.confirm_delete = None;
        }
    }

    /// 並べ替えの値。数値が無いときは 0(本家 getSortKey の `value || 0`)
    fn sort_value(&self, shared: &Shared, i: usize, key: &str) -> SortValue {
        let m = master();
        let p = &shared.box_file.list[i];
        let result = self.results.get(i).and_then(|r| r.as_ref());
        let base = m.pokemon(&p.name);
        let num = |v: Option<f64>| SortValue::Num(v.filter(|x| !x.is_nan()).unwrap_or(0.0));
        let text = |v: &str| SortValue::Str(kana_sort_key(v));
        match key {
            "index" => num(Some(i as f64)),
            // 本家: 除外(-1)は固定(1)の後ろに並べる
            "edit" => num(p.fix.map(|f| if f == -1.0 { 2.0 } else { f })),
            // 本家は並べ替えに図鑑の並び順(order)を使う
            "pokemonSeedNo" => num(base_of(p, result).and_then(seed_of).map(|b| b.order as f64)),
            "pokemonNo" => num(base_of(p, result).map(|b| b.order as f64)),
            "hitCheckList" => num(Some(result.map_or(0, |r| r.hit_check_list.len()) as f64)),
            "name" => text(&p.name),
            "memo" => text(p.memo.as_deref().unwrap_or("")),
            // Lv更新の直後は並びを動かさないよう、更新前のLvで並べる
            "lv" => num(Some(self.sort_lv.get(&i).copied().unwrap_or(p.lv))),
            // 本家と同じく補正後のスキルLv
            "skillLv" => num(result.map(|r| r.pokemon.fixed_skill_lv)),
            "foodNameList" => text(&p.food_list.join(",")),
            "natureName" => text(&p.nature),
            "score" => num(result.map(|r| r.pokemon.score)),
            "candy" => num(base.and_then(|b| shared.config.candy.bag.get(&b.candy_name).copied())),
            "training" => num(p.training),
            "nextExp" => num(p.next_exp),
            "no" => num(base.map(|b| b.no as f64)),
            "afterList" => text(&result.map_or_else(|| base.map(|b| b.after_list.join(",")).unwrap_or_default(), |r| r.pokemon.after_list.join(","))),
            "berryName" => text(base.map(|b| m.berries[b.berry].name.as_str()).unwrap_or("")),
            "skillName" => text(base.map(|b| m.pokemon_skill(b).name.as_str()).unwrap_or("")),
            "sleepTime" => num(p.sleep_time),
            _ => {
                if let Some(slot) = SUB_SKILL_LV.iter().position(|lv| key == format!("subSkill{lv}")) {
                    let name = p.sub_skill_list.get(slot).map(|n| m.sub_skill(n).map(|x| x.short.as_str()).unwrap_or(n)).unwrap_or("");
                    return text(name);
                }
                if let Some(n) = CANDY_COLUMNS.iter().position(|(k, _)| *k == key) {
                    let r = calc_require_info(p, result.and_then(|r| r.pokemon.nature).map(|n| &m.natures[n]), &shared.config.candy);
                    return num(require_value(&r, n));
                }
                if let Some(n) = m.foods.iter().position(|f| f.name == key) {
                    return num(result.and_then(|r| r.pokemon.food_count.get(n).copied()));
                }
                if let Some((k, geometric)) = parse_eval_avg_key(key) {
                    let levels = shared.config.select_evaluate.enabled_levels();
                    let v = result
                        .and_then(|r| r.evaluate_result.as_ref())
                        .and_then(|e| e.evaluation_average(&levels, EVAL_KINDS[k].0, geometric).best.map(|(_, s)| s));
                    return num(v);
                }
                if let Some((k, kind, lv)) = parse_eval_key(key) {
                    let v = result
                        .and_then(|r| r.evaluate_result.as_ref())
                        .and_then(|e| e.best.get(&lv))
                        .and_then(|b| b.get(EVAL_KINDS[k].0))
                        .map(|x| if kind { x.value } else { x.score });
                    return num(v);
                }
                match DETAIL_COLUMNS.iter().find(|(k, _, _, _)| *k == key) {
                    Some((_, _, _, get)) => num(result.map(|r| get(&r.pokemon))),
                    None => num(None),
                }
            }
        }
    }
    fn import_window(&mut self, ctx: &egui::Context, shared: &mut Shared) {
        if !self.import_open {
            return;
        }
        let mut open = true;
        egui::Window::new("TSVの取り込み・書き出し").id(egui::Id::new("tsv_window")).open(&mut open).default_width(900.0).show(ctx, |ui| {
            let mut cols = TsvColumns::from_config(&shared.config);
            egui::CollapsingHeader::new("列番号設定").default_open(true).show(ui, |ui| {
                ui.label("列番号を空にすると取り込み・書き出しの対象外になります。取り込み時はその情報が欠けるので注意してください。");
                if tsv_columns_ui(ui, &mut cols) {
                    cols.save_to_config(&mut shared.config);
                    shared.save_config();
                }
            });
            ui.separator();

            ui.columns(2, |c| {
                let ui = &mut c[0];
                ui.horizontal(|ui| {
                    if ui.button("書き出す").clicked() {
                        self.export_text = box_io::export_tsv(&shared.box_file.list, &cols);
                    }
                });
                egui::ScrollArea::vertical().id_salt("export").max_height(360.0).show(ui, |ui| {
                    ui.add(egui::TextEdit::multiline(&mut self.export_text).desired_width(f32::INFINITY).desired_rows(16).code_editor());
                });

                let ui = &mut c[1];
                // 貼り付けた内容を今の列設定で読んだときの件数
                let lines = self.import_text.lines().filter(|l| !l.trim().is_empty()).count();
                let readable = if lines == 0 { 0 } else { box_io::import_tsv(&self.import_text, &cols).len() };
                ui.horizontal(|ui| {
                    if ui.add_enabled(readable > 0, egui::Button::new("取り込む")).on_hover_text("今のボックスは置き換えられます").clicked() {
                        let list = box_io::import_tsv(&self.import_text, &cols);
                        self.import_message = format!("{}匹を取り込みました", list.len());
                        shared.box_file.list = list;
                        shared.save_box();
                        self.selected.clear();
                        self.delete_pending.clear();
                        self.clear_results();
                        self.import_text.clear();
                    } else if lines > 0 {
                        let text = format!("{lines}行中 {readable}匹を読み込めます");
                        if readable < lines {
                            ui.colored_label(ui.visuals().warn_fg_color, text).on_hover_text("読めない行は名前・Lv・食材・サブスキル・せいかくを確認するか、列番号設定を見直してください");
                        } else {
                            ui.label(text);
                        }
                    } else {
                        ui.label(&self.import_message);
                    }
                });
                egui::ScrollArea::vertical().id_salt("import").max_height(360.0).show(ui, |ui| {
                    ui.add(egui::TextEdit::multiline(&mut self.import_text).hint_text("スプレッドシート等からコピーした TSV を貼り付け").desired_width(f32::INFINITY).desired_rows(16).code_editor());
                });
            });
        });
        if !open {
            self.import_open = false;
        }
    }
}

/// 列番号の入力欄(本家と同じ項目)。変更があれば true
fn tsv_columns_ui(ui: &mut egui::Ui, cols: &mut TsvColumns) -> bool {
    cols.food_list.resize(3, None);
    cols.sub_skill_list.resize(5, None);
    let [f1, f2, f3] = &mut cols.food_list[..] else { unreachable!() };
    let [s1, s2, s3, s4, s5] = &mut cols.sub_skill_list[..] else { unreachable!() };
    let fields: [(&str, &mut Option<usize>); 20] = [
        ("名前", &mut cols.name),
        ("Lv", &mut cols.lv),
        ("スキルLv", &mut cols.skill_lv),
        ("食材ABC", &mut cols.food_abc),
        ("食材1", f1),
        ("食材2", f2),
        ("食材3", f3),
        ("サブスキル1", s1),
        ("サブスキル2", s2),
        ("サブスキル3", s3),
        ("サブスキル4", s4),
        ("サブスキル5", s5),
        ("せいかく", &mut cols.nature),
        ("色違い", &mut cols.shiny),
        ("固定", &mut cols.fix),
        ("睡眠時間", &mut cols.sleep_time),
        ("目標Lv", &mut cols.training),
        ("次Lv迄のExp", &mut cols.next_exp),
        ("メモ", &mut cols.memo),
        ("お気に入り", &mut cols.favorite),
    ];
    let mut changed = false;
    egui::Grid::new("tsv_columns").num_columns(10).spacing([8.0, 4.0]).show(ui, |ui| {
        for (i, (label, value)) in fields.into_iter().enumerate() {
            ui.label(label);
            let mut text = value.map(|v| v.to_string()).unwrap_or_default();
            if ui.add(egui::TextEdit::singleline(&mut text).hint_text("なし").desired_width(36.0)).changed() {
                let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
                *value = digits.parse().ok().filter(|&v| v > 0);
                changed = true;
            }
            if i % 5 == 4 {
                ui.end_row();
            }
        }
    });
    changed
}

/// 右寄せの数値
fn right(ui: &mut egui::Ui, text: String) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.label(text);
    });
}

/// "energy_percentile_60" → (EVAL_KINDS の位置, 元値か, レベル)
fn parse_eval_avg_key(key: &str) -> Option<(usize, bool)> {
    let mut it = key.split('_');
    let k = EVAL_KINDS.iter().position(|(x, _)| Some(*x) == it.next())?;
    if it.next()? != "percentile" {
        return None;
    }
    let geometric = match it.next()? {
        "average" => false,
        "geometricMean" => true,
        _ => return None,
    };
    Some((k, geometric))
}

fn parse_eval_key(key: &str) -> Option<(usize, bool, EvalLv)> {
    let mut it = key.split('_');
    let k = EVAL_KINDS.iter().position(|(x, _)| Some(*x) == it.next())?;
    let value = match it.next()? {
        "percentile" => false,
        "value" => true,
        _ => return None,
    };
    let lv = match it.next()? {
        "max" => EvalLv::Max,
        x => EvalLv::Lv(x.parse().ok()?),
    };
    Some((k, value, lv))
}

/// 名前(本家 name-label.vue): 進化を仮定したら「進化前→」、色違いは赤字、メモ列を出さないときは名前の下にメモ
fn name_cell(ui: &mut egui::Ui, p: &BoxPokemon, result: Option<&BoxResult>, memo_column: bool) {
    let m = master();
    let name = result.map_or(p.name.as_str(), |r| m.pokemon[r.pokemon.base].name.as_str());
    let mut text = String::new();
    if p.fix == Some(1.0) {
        text.push('📌');
    }
    let before = result.map(|r| r.before_name.as_str()).filter(|b| !b.is_empty() && *b != name);
    let mut main = egui::RichText::new(format!("{text}{name}{}", if p.favorite { "⭐" } else { "" }));
    if p.shiny {
        main = main.strong().color(egui::Color32::from_rgb(0xee, 0x55, 0x22));
    }
    let memo = p.memo.as_deref().filter(|x| !x.is_empty() && !memo_column);
    let name_line = |ui: &mut egui::Ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            if let Some(b) = before {
                ui.label(egui::RichText::new(format!("{b}→")).size(10.0));
            }
            ui.label(main);
        });
    };
    match memo {
        Some(memo) => {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                name_line(ui);
                ui.label(egui::RichText::new(memo).size(10.0).color(style::muted()));
            });
        }
        None => name_line(ui),
    }
}

/// サブスキル1枠を省略名チップで表示する(他画面のボックス一覧用)
pub(crate) fn sub_skill_chip(ui: &mut egui::Ui, name: &str, slot: usize, p: &BoxPokemon) {
    sub_skill_label(ui, name, slot, p, None, 1);
}

/// サブスキル(本家 sub-skill-label.vue): レア度で色分けし、まだ解放されていないものは薄く、
/// 銀のタネで上位のサブスキルになったものは赤字にしてタネの印を付ける
fn sub_skill_label(ui: &mut egui::Ui, name: &str, slot: usize, p: &BoxPokemon, result: Option<&BoxResult>, short: u8) {
    let m = master();
    let enabled = result.and_then(|r| r.pokemon.sub_skill_list.get(slot).copied().flatten()).map(|i| &m.sub_skills[i]);
    let sub = enabled.or_else(|| m.sub_skill(name));
    let fix = enabled.is_some_and(|x| x.name != name);
    let seed = result.is_some_and(|r| r.pokemon.next_sub_skill_list.get(slot).copied().unwrap_or(false));
    let disabled = p.lv < SUB_SKILL_LV[slot] as f64;
    let text = sub.map_or("-", |x| sub_skill_short_text(x, short));
    let (bg, border, color) = match sub.map_or(1, |x| x.rarity) {
        2 => (0xeaf5ff, 0x9dc9ef, 0x2c5277),
        3 => (0xfff4d9, 0xe5bd70, 0x76511f),
        _ => (0xf6f7fc, 0xbfc8de, 0x3b4663),
    };
    let hex = |c: u32| egui::Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let alpha = |c: egui::Color32| if disabled { c.gamma_multiply(style::disabled_alpha()) } else { c };
    let size = egui::TextStyle::Body.resolve(ui.style()).size * 0.8;
    let width = size * sub_skill_chip_em(short);
    // ダークの未解放は背景を沈ませる代わりに、文字は明るい灰色にして読めるようにする
    let text_color = if disabled && style::is_dark() {
        if fix { egui::Color32::from_rgb(0xff, 0x8a, 0x8a) } else { hex(dim_text(sub.map_or(1, |x| x.rarity))) }
    } else {
        alpha(if fix { egui::Color32::RED } else { hex(color) })
    };
    let galley = ui.painter().layout_no_wrap(text.to_string(), egui::FontId::proportional(size), text_color);
    let (rect, r) = ui.allocate_exact_size(egui::vec2(width.max(galley.size().x + 4.0), galley.size().y + 4.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect(rect, 5.0, alpha(hex(bg)), egui::Stroke::new(1.0, alpha(hex(border))), egui::StrokeKind::Inside);
    painter.galley(rect.center() - galley.size() / 2.0, galley, text_color);
    if seed {
        // 本家はタネの画像を右上に重ねる
        painter.circle(rect.right_top() + egui::vec2(-1.0, 1.0), 3.5, hex(0xc8ccd4), egui::Stroke::new(1.0, hex(0x8a909c)));
    }
    let hover = if fix { format!("{name} → {}", sub.map_or("", |x| x.name.as_str())) } else { name.to_string() };
    r.on_hover_text(hover);
}

/// ダークの未解放チップの文字色。レア度の色味を残しつつ、暗い背景で読める明るさにする
pub(super) fn dim_text(rarity: u32) -> u32 {
    match rarity {
        2 => 0xa9d3f7,
        3 => 0xf0cf8a,
        _ => 0xd0d6e4,
    }
}

/// 整理備考(本家 index.vue の hitCheckList)
fn hit_check_cell(ui: &mut egui::Ui, p: &BoxPokemon, result: Option<&BoxResult>, shiny_lock: bool) {
    let m = master();
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        if p.favorite {
            ui.label("⭐お気に入り");
        }
        if p.shiny && shiny_lock {
            ui.label("✨色違い");
        }
        for hit in result.map_or(&[][..], |r| &r.hit_check_list[..]) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                ui.label("✅");
                match hit {
                    CheckHit::Food(f) => {
                        food_icon::food_icon(ui, &m.foods[*f].name, 20.0).on_hover_text(&m.foods[*f].name);
                    }
                    _ => {
                        ui.label(hit.label());
                    }
                }
            });
        }
    });
}

/// 厳選の値(本家 evaluate-result.vue)
/// 値のクリックで厳選詳細を開く(最大の列を除く)。クリックされた進化先を返す
fn eval_cell(ui: &mut egui::Ui, result: Option<&BoxResult>, k: usize, lv: EvalLv, value: bool, detail: bool, pure_mint: bool) -> Option<String> {
    let rows = eval_rows(result, k, lv, value, detail);
    eval_rows_ui(ui, rows, EVAL_KINDS[k].0, value, lv != EvalLv::Max, detail, pure_mint)
}

fn eval_rows_ui(
    ui: &mut egui::Ui,
    rows: Vec<(String, Option<f64>, bool, Option<f64>)>,
    key: &str,
    value: bool,
    clickable: bool,
    detail: bool,
    pure_mint: bool,
) -> Option<String> {
    let mut clicked = None;
    // 本家の .link(青字に下線)
    let mut value_label = |ui: &mut egui::Ui, text: egui::RichText, after: &str, has_value: bool| {
        if !clickable || !has_value {
            return ui.add(egui::Label::new(text));
        }
        let r = ui.add(egui::Label::new(text.color(style::pick(0x0044cc, 0x7fb0ff)).underline()).sense(egui::Sense::click()));
        if r.hovered() {
            ui.painter().rect_filled(r.rect, 0.0, egui::Color32::from_rgba_unmultiplied(0x00, 0x44, 0x88, 0x11));
        }
        let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
        if r.clicked() {
            clicked = Some(after.to_string());
        }
        r
    };
    ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (after, v, best, diff) in rows {
            let text = v.map_or_else(|| "-".to_string(), |v| eval_text(v, key, value));
            let style = |t: egui::RichText| if best { t.strong() } else { t };
            // 増えたら赤、減ったら青
            let diff_label = |ui: &mut egui::Ui| {
                if let Some(d) = diff {
                    let color = if d > 0.0 { egui::Color32::RED } else if d < 0.0 { egui::Color32::BLUE } else { ui.visuals().text_color() };
                    ui.label(style(egui::RichText::new(diff_text(d, key, value)).size(10.0).color(color)));
                } else if pure_mint && detail {
                    ui.label("");
                }
            };
            let short_after = short_pokemon_name(&after);
            if detail {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        diff_label(ui);
                        ui.allocate_ui_with_layout(
                            egui::vec2(if key == "energy" && value { 52.0 } else { 46.0 }, 16.0),
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| value_label(ui, style(egui::RichText::new(text).size(11.0)), &after, v.is_some()),
                        );
                        ui.label(style(egui::RichText::new(short_after).size(10.0)));
                    });
                });
            } else {
                ui.label(style(egui::RichText::new(short_after).size(10.0)));
                value_label(ui, style(egui::RichText::new(text).size(11.0)), &after, v.is_some());
                diff_label(ui);
            }
        }
    });
    clicked
}

/// 表示設定(本家 index.vue の SettingButton「表示設定」)
fn display_setting(ui: &mut egui::Ui, shared: &mut Shared) {
    let mut s = ListSetting::load(shared);
    let mut candy = (shared.config.candy.boost_multiply, shared.config.candy.boost_shard);
    let mut changed = false;
    style::setting(ui, "box_display", "表示設定", &style::plain("表示設定"), false, |ui| {
        ui.set_max_width(560.0);
        egui::Grid::new("box_display_grid").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
            let th = |ui: &mut egui::Ui, t: &str| {
                ui.vertical(|ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    style::th(ui, t);
                });
            };
            th(ui, "サブスキル名省略");
            ui.horizontal(|ui| {
                for (v, l) in [(0, "省略なし"), (1, "省略"), (2, "省略Lv2")] {
                    changed |= ui.radio_value(&mut s.sub_skill_short, v, l).changed();
                }
            });
            ui.end_row();

            th(ui, "メモ");
            changed |= ui.checkbox(&mut s.memo, "メモを列として表示").changed();
            ui.end_row();

            th(ui, "厳選");
            ui.vertical(|ui| {
                for (v, l) in [(0.0, "非表示"), (1.0, "総合スコアのみ"), (2.0, "総合スコア＆とくい"), (3.0, "総合スコア＆きのみ＆食材＆スキル")] {
                    changed |= ui.radio_value(&mut s.evaluate_list, v, l).changed();
                }
                style::small(ui, "きのみはきのみの数、食材は食材の数、スキルは発動期待値で評価しています。", 300.0);
                ui.add_space(5.0);
                changed |= ui.checkbox(&mut s.select_energy, "厳選元値表示").changed();
                style::small(ui, "厳選度の場合はエナジー、とくい厳選度の場合はその分野の数量を表示するかどうかのオプションです。", 300.0);
                ui.add_space(5.0);
                changed |= ui.checkbox(&mut s.select_detail, "最適でない進化先の厳選値も表示").changed();
                style::small(ui, "進化先が複数あるポケモンについて、最も適正が高い進化先以外の結果もすべて表示します。", 300.0);
            });
            ui.end_row();

            th(ui, "アメ情報");
            ui.vertical(|ui| {
                changed |= ui.checkbox(&mut s.candy, "アメ情報").changed();
                ui.horizontal(|ui| {
                    ui.label("ブーストEXP倍率");
                    changed |= style::number(ui, &mut candy.0, 0.1, 50.0);
                    ui.label("倍");
                });
                ui.horizontal(|ui| {
                    ui.label("ブーストかけら倍率");
                    changed |= style::number(ui, &mut candy.1, 0.1, 50.0);
                    ui.label("倍");
                });
            });
            ui.end_row();

            th(ui, "基礎情報");
            changed |= ui.checkbox(&mut s.base_info, "基礎情報").changed();
            ui.end_row();

            th(ui, "睡眠時間");
            changed |= ui.checkbox(&mut s.sleep_time, "睡眠時間を列として表示").changed();
            ui.end_row();

            th(ui, "食材数");
            changed |= ui.checkbox(&mut s.food_info, "食材数").changed();
            ui.end_row();

            th(ui, "シミュ詳細");
            changed |= ui.checkbox(&mut s.simulated_info, "シミュ詳細").changed();
            ui.end_row();

            th(ui, "表示設定");
            ui.vertical(|ui| {
                changed |= ui.checkbox(&mut s.fix_score, "スコアまで列固定").changed();
                ui.horizontal(|ui| {
                    ui.label("1ページ表示件数");
                    changed |= style::opt_number(ui, "box_page_unit", &mut s.page_unit, false, 50.0, "");
                    ui.label("件");
                });
            });
            ui.end_row();
        });
    });
    if changed {
        shared.config.candy.boost_multiply = candy.0;
        shared.config.candy.boost_shard = candy.1;
        s.save(shared);
    }
}

/// 操作列のアイコン(本家 index.vue の SVG)
#[derive(Clone, Copy)]
pub(super) enum Icon {
    Edit,
    Delete,
    Fix,
    Exclude,
    /// お気に入り(本家 star-icon.vue)
    Star,
}

/// アイコンのボタン(16×16)
pub(super) fn icon_button(ui: &mut egui::Ui, icon: Icon, color: egui::Color32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let color = if response.hovered() { color.gamma_multiply(0.7) } else { color };
    let p = ui.painter();
    // 本家の SVG は 100×100 の座標
    let at = |x: f32, y: f32| rect.min + egui::vec2(x, y) * (rect.width() / 100.0);
    let poly = |pts: &[(f32, f32)]| egui::Shape::convex_polygon(pts.iter().map(|&(x, y)| at(x, y)).collect(), color, egui::Stroke::NONE);
    match icon {
        Icon::Edit => {
            p.add(poly(&[(0.0, 100.0), (0.0, 80.0), (60.0, 20.0), (80.0, 40.0), (20.0, 100.0)]));
            p.add(poly(&[(65.0, 15.0), (80.0, 0.0), (100.0, 20.0), (85.0, 35.0)]));
        }
        Icon::Delete => {
            p.rect_filled(egui::Rect::from_min_max(at(10.0, 15.0), at(90.0, 30.0)), 0.0, color);
            p.rect_filled(egui::Rect::from_min_max(at(40.0, 0.0), at(60.0, 15.0)), 0.0, color);
            p.add(poly(&[(30.0, 100.0), (20.0, 40.0), (80.0, 40.0), (70.0, 100.0)]));
        }
        Icon::Star => {
            // 本家 star-icon.vue の頂点。凹多角形は塗れないので、中心から三角形に分けて塗る
            const PTS: [(f32, f32); 10] =
                [(50.0, 10.0), (61.8, 38.2), (92.4, 38.2), (67.6, 56.2), (77.3, 85.0), (50.0, 67.3), (22.7, 85.0), (32.4, 56.2), (7.6, 38.2), (38.2, 38.2)];
            let center = at(50.0, 52.0);
            for k in 0..PTS.len() {
                let (a, b) = (PTS[k], PTS[(k + 1) % PTS.len()]);
                p.add(egui::Shape::convex_polygon(vec![center, at(a.0, a.1), at(b.0, b.1)], color, egui::Stroke::new(0.5, color)));
            }
        }
        // 人の形(頭と体)。固定は右に＋、除外は斜線
        Icon::Fix | Icon::Exclude => {
            let (cx, w) = if matches!(icon, Icon::Fix) { (36.0, 64.0) } else { (50.0, 70.0) };
            p.circle_filled(at(cx, 30.0), rect.width() * 0.19, color);
            let body = egui::Rect::from_min_max(at(cx - w / 2.0, 58.0), at(cx + w / 2.0, 92.0));
            p.rect_filled(body, egui::CornerRadius { nw: 7, ne: 7, sw: 1, se: 1 }, color);
            if matches!(icon, Icon::Fix) {
                let stroke = egui::Stroke::new(2.0, color);
                p.line_segment([at(86.0, 34.0), at(86.0, 66.0)], stroke);
                p.line_segment([at(70.0, 50.0), at(100.0, 50.0)], stroke);
            } else {
                let bg = ui.visuals().extreme_bg_color;
                p.line_segment([at(4.0, 4.0), at(96.0, 96.0)], egui::Stroke::new(4.0, bg));
                p.line_segment([at(4.0, 4.0), at(96.0, 96.0)], egui::Stroke::new(2.0, color));
            }
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl BoxView {
    /// 列フィルタのポップアップ(本家 table-column-filter.vue)
    fn show_filter_popup(&mut self, ctx: &egui::Context) {
        let Some(mut popup) = self.filter_popup.take() else {
            return;
        };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            return;
        }
        let pos = match &popup {
            FilterPopup::Lv { pos, .. } | FilterPopup::Berry { pos, .. } => *pos,
        };
        let mut close = false;
        let area = egui::Area::new(egui::Id::new("box_col_filter"))
            .fixed_pos(pos)
            .constrain(true)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).inner_margin(10.0).show(ui, |ui| {
                    ui.set_width(240.0);
                    match &mut popup {
                        FilterPopup::Lv { min, max, .. } => {
                            ui.label(egui::RichText::new("Lvのフィルタ").strong());
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label("最小値");
                                ui.add(egui::Slider::new(min, 1..=100));
                            });
                            ui.horizontal(|ui| {
                                ui.label("最大値");
                                ui.add(egui::Slider::new(max, 1..=100));
                            });
                            let valid = *min <= *max;
                            if !valid {
                                ui.label(egui::RichText::new("最小値は最大値以下にしてください。").color(style::danger_color()));
                            }
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if style::form_button(ui, "クリア", style::ButtonKind::Normal).clicked() {
                                    self.lv_filter = None;
                                    self.page = 0;
                                    close = true;
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.add_enabled_ui(valid, |ui| style::form_button(ui, "決定", style::ButtonKind::Execute)).inner.clicked() {
                                        self.lv_filter = Some((*min, *max));
                                        self.page = 0;
                                        close = true;
                                    }
                                });
                            });
                        }
                        FilterPopup::Berry { selected, .. } => {
                            ui.label(egui::RichText::new("きのみのフィルタ").strong());
                            ui.add_space(4.0);
                            let m = master();
                            egui::Grid::new("box_berry_filter_grid").num_columns(2).spacing([12.0, 4.0]).show(ui, |ui| {
                                for (idx, berry) in m.berries.iter().enumerate() {
                                    let mut checked = selected.contains(&berry.name);
                                    if ui.checkbox(&mut checked, &berry.name).changed() {
                                        if checked {
                                            selected.insert(berry.name.clone());
                                        } else {
                                            selected.remove(&berry.name);
                                        }
                                    }
                                    if idx % 2 == 1 {
                                        ui.end_row();
                                    }
                                }
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if style::form_button(ui, "クリア", style::ButtonKind::Normal).clicked() {
                                    self.berry_filter.clear();
                                    self.page = 0;
                                    close = true;
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if style::form_button(ui, "決定", style::ButtonKind::Execute).clicked() {
                                        self.berry_filter = selected.clone();
                                        self.page = 0;
                                        close = true;
                                    }
                                });
                            });
                        }
                    }
                });
            });
        let outside_click = ctx.input(|i| i.pointer.any_pressed()) && !area.response.contains_pointer();
        if !close && !outside_click {
            self.filter_popup = Some(popup);
        }
    }
}

/// 表見出しの列フィルタアイコン(14×14)
fn filter_icon_button(ui: &mut egui::Ui, active: bool, title: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let color = if active {
            // 視認性の高いビビッドオレンジ
            style::pick(0xe85d04, 0xff8533)
        } else {
            ui.visuals().text_color().gamma_multiply(if response.hovered() { 0.85 } else { 0.45 })
        };
        if active {
            let bg_alpha = if response.hovered() { 0.28 } else { 0.18 };
            ui.painter().rect_filled(rect, 3.0, color.gamma_multiply(bg_alpha));
        } else if response.hovered() {
            ui.painter().rect_filled(rect, 2.0, ui.visuals().widgets.hovered.bg_fill);
        }
        let at = |x: f32, y: f32| rect.min + egui::vec2(x, y) * (rect.width() / 100.0);
        let poly = |pts: &[(f32, f32)]| egui::Shape::convex_polygon(pts.iter().map(|&(x, y)| at(x, y)).collect(), color, egui::Stroke::NONE);
        // 漏斗の形: 上の台形＋下の脚
        ui.painter().add(poly(&[(10.0, 18.0), (90.0, 18.0), (58.0, 54.0), (42.0, 54.0)]));
        ui.painter().add(poly(&[(42.0, 54.0), (58.0, 54.0), (58.0, 84.0), (42.0, 76.0)]));
    }
    let tip = if active { format!("{title}のフィルタ（絞り込み中）") } else { format!("{title}のフィルタ") };
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip)
}

fn shift_set_on_remove(set: &mut HashSet<usize>, removed: usize) {
    *set = set
        .iter()
        .filter_map(|&idx| {
            if idx == removed {
                None
            } else if idx > removed {
                Some(idx - 1)
            } else {
                Some(idx)
            }
        })
        .collect();
}

fn shift_set_on_insert(set: &mut HashSet<usize>, inserted: usize) {
    *set = set.iter().map(|&idx| if idx >= inserted { idx + 1 } else { idx }).collect();
}

fn shift_set_on_move(set: &mut HashSet<usize>, from: usize, to: usize) {
    let had_from = set.contains(&from);
    shift_set_on_remove(set, from);
    shift_set_on_insert(set, to);
    if had_from {
        set.insert(to);
    }
}

fn candy_boost_summary(list: &[BoxPokemon], config: &pokesle_core::config::Config, include_normal: bool) -> (f64, f64, f64) {
    let m = master();
    let mut shard = 0.0;
    let mut candy = 0.0;
    let mut candy_by_name: HashMap<&str, f64> = HashMap::new();

    for p in list {
        let Some(base) = m.pokemon(&p.name) else { continue };
        let info = calc_require_info(p, m.nature(&p.nature), &config.candy);
        if let Some(best_boost_num) = info.best_boost_candy_num {
            shard += info.best_boost_candy_shard.unwrap_or(0.0)
                + if include_normal { info.best_normal_candy_shard.unwrap_or(0.0) } else { 0.0 };
            candy += best_boost_num + if include_normal { info.best_normal_candy_num.unwrap_or(0.0) } else { 0.0 };
        } else {
            shard += info.boost_candy_shard.unwrap_or(0.0);
            candy += info.boost_candy_num.unwrap_or(0.0);
        }
        *candy_by_name.entry(base.candy_name.as_str()).or_default() += info.boost_candy_num.unwrap_or(0.0);
    }

    let mut shortage = 0.0;
    for (name, required) in candy_by_name {
        let bag = config.candy.bag.get(name).copied().unwrap_or(0.0);
        shortage += (required - bag).max(0.0);
    }
    (shard, candy, shortage)
}

fn candy_boost_summary_ui(ui: &mut egui::Ui, shared: &mut Shared) {
    let mut setting = ListSetting::load(shared);
    let (shard, candy, shortage) = candy_boost_summary(&shared.box_file.list, &shared.config, setting.candy_boost_include_normal);
    let s = (shortage / 3.0).ceil();
    let m = (shortage / 20.0).ceil();
    let l = (shortage / 100.0).ceil();

    egui::Frame::new()
        .fill(style::surface())
        .stroke(egui::Stroke::new(1.0, style::line_color()))
        .corner_radius(6)
        .inner_margin(8)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(12.0, 4.0);
                style::th(ui, "サマリ情報");
                if ui.checkbox(&mut setting.candy_boost_include_normal, "ブースト外も集計対象にする").changed() {
                    setting.save(shared);
                }
                ui.label(format!("かけら合計: {}", fmt_num(shard)));
                ui.label(format!("消費アメ合計: {}", fmt_num(candy)));
                ui.label(format!("不足アメ: {} (ばんのうアメ換算 S: {} / M: {} / L: {})", fmt_num(shortage), fmt_num(s), fmt_num(m), fmt_num(l)));
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_indices_on_remove_and_move() {
        let mut set: HashSet<usize> = [0, 2, 4].into_iter().collect();
        shift_set_on_remove(&mut set, 2);
        assert_eq!(set, [0, 3].into_iter().collect());

        let mut set: HashSet<usize> = [1, 3].into_iter().collect();
        shift_set_on_move(&mut set, 1, 2);
        assert_eq!(set, [2, 3].into_iter().collect());
    }

    #[test]
    fn keyword_groups_split_and_or() {
        assert_eq!(split_keyword_groups("ピカチュウ ライチュウ"), vec![vec!["ピカチュウ", "ライチュウ"]]);
        assert_eq!(split_keyword_groups("ピカチュウ AND きのみS"), vec![vec!["ピカチュウ", "きのみS"]]);
        assert_eq!(
            split_keyword_groups("ピカチュウ きのみS | ライチュウ OR ゲンガー AND おてボ"),
            vec![vec!["ピカチュウ", "きのみS"], vec!["ライチュウ"], vec!["ゲンガー", "おてボ"]]
        );
        assert!(split_keyword_groups("  | OR  ").is_empty());
    }

    #[test]
    fn sort_direction_prefers_descending_for_numeric_columns() {
        let mut sort = Vec::new();
        // スコア等の数値列は初回クリックで降順(-1) → 昇順(1) → 解除
        toggle_sort(&mut sort, "score", false, Col::Score.sort_descending_first());
        assert_eq!(sort, vec![("score".into(), -1)]);
        toggle_sort(&mut sort, "score", false, Col::Score.sort_descending_first());
        assert_eq!(sort, vec![("score".into(), 1)]);
        toggle_sort(&mut sort, "score", false, Col::Score.sort_descending_first());
        assert!(sort.is_empty());

        // No・Lv 等は従来通り昇順(1) → 降順(-1) → 解除
        toggle_sort(&mut sort, "lv", false, Col::Lv.sort_descending_first());
        assert_eq!(sort, vec![("lv".into(), 1)]);
        toggle_sort(&mut sort, "lv", false, Col::Lv.sort_descending_first());
        assert_eq!(sort, vec![("lv".into(), -1)]);
        toggle_sort(&mut sort, "lv", false, Col::Lv.sort_descending_first());
        assert!(sort.is_empty());
    }
}
