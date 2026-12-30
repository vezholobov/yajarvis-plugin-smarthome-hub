//! Декларативные виджеты YaJarvis для главной страницы (`panel.widget.render` / `panel.widget.action`),
//! живое состояние карточки (`panel.state`), действия (`panel.action`) и живая страница плагина
//! (`panel.page.render` с таблицей подключённых провайдеров и кликабельными ссылками на веб-панель).

use crate::hub::{short_hash, Hub};
use crate::model::{ControlRequest, Device, HubSnapshot, ProviderStatus};
use serde_json::{json, Value};
use std::time::Duration;

fn has_cap(params: &Value, cap: &str) -> bool {
    params
        .get("capabilities")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(cap)))
}

pub fn render_widget(hub: &Hub, params: &Value) -> Result<Value, String> {
    let widget_id = params
        .get("id")
        .or_else(|| params.get("widget"))
        .and_then(Value::as_str)
        .unwrap_or("hub");
    let mut snap = hub.snapshot();
    if snap.updated_at == 0 {
        snap = hub.refresh_all();
    }

    let supports_tiles = has_cap(params, "tiles");
    let supports_link = has_cap(params, "link");

    match widget_id {
        "sensors" => Ok(render_sensors(&snap, hub, supports_link)),
        _ => Ok(render_hub(&snap, hub, supports_tiles, supports_link)),
    }
}

fn tile_icon_for(kind: &str) -> &'static str {
    match kind {
        "light" | "chandelier" | "strip" | "meter_hot" => "sun",
        "socket" | "switch" | "charger" => "bolt",
        "thermostat" | "humidifier" | "purifier" | "meter_cold" => "cloud",
        "vacuum" => "tune",
        "tv" => "video",
        "speaker" => "speaker",
        "camera" | "intercom" | "doorbell" => "shield",
        "curtain" => "home",
        "router" => "wifi",
        _ => "bolt",
    }
}

fn compact_device_status(d: &Device) -> Option<String> {
    if !d.online {
        return Some("офл.".into());
    }
    let s = d.subtitle.trim();
    if s.is_empty()
        || matches!(
            s,
            "Включено" | "Выключено" | "В сети" | "Офлайн" | "Неизвестно"
        )
    {
        return None;
    }
    if let Some(rest) = s.strip_prefix("Яркость ") {
        return Some(rest.to_string());
    }
    Some(clip_chars(s, 18))
}

fn device_action_label(d: &Device) -> String {
    let emoji = d.emoji();
    if let Some(status) = compact_device_status(d) {
        let name = clip_chars(&d.name, 22);
        clip_chars(&format!("{emoji} {name} · {status}"), 46)
    } else {
        let name = clip_chars(&d.name, 38);
        clip_chars(&format!("{emoji} {name}"), 46)
    }
}

fn render_hub(snap: &HubSnapshot, hub: &Hub, supports_tiles: bool, supports_link: bool) -> Value {
    let active_room = hub.widget_room();
    let connected_names: Vec<&str> = snap
        .providers
        .iter()
        .filter(|p| p.connected && (p.device_count > 0 || !p.error.is_empty()))
        .map(|p| match p.id.as_str() {
            "yandex" => "Яндекс",
            "xiaomi" => "Xiaomi",
            "homeassistant" => "HA",
            "smartlife" => "Smart Life",
            "zigbee" => "Zigbee",
            _ => p.name.as_str(),
        })
        .collect();

    let controllable: Vec<&Device> = snap
        .devices
        .iter()
        .filter(|d| d.can_toggle && !d.is_meter())
        .collect();
    let on_count = controllable.iter().filter(|d| d.on == Some(true)).count();
    let total_count = snap.devices.len();

    let badge = if total_count == 0 {
        "Нет устройств".to_string()
    } else if on_count > 0 {
        format!("{on_count} вкл · {total_count}")
    } else {
        format!("{total_count} устр.")
    };
    let accent = if total_count == 0 {
        "warn"
    } else if on_count > 0 {
        "acc"
    } else {
        "ok"
    };

    let subtitle = match hub.ui_url() {
        Some(url) if !connected_names.is_empty() && !supports_link => {
            format!("{} · панель: {url}", connected_names.join(" + "))
        }
        Some(_) if !connected_names.is_empty() => connected_names.join(" + "),
        Some(url) => format!("Панель с плитками: {url}"),
        None if !connected_names.is_empty() => connected_names.join(" + "),
        None => "Подключите Яндекс или Xiaomi в настройках YaJarvis".into(),
    };

    let mut blocks: Vec<Value> = Vec::new();

    if total_count == 0 {
        let errs: Vec<String> = snap
            .providers
            .iter()
            .filter(|p| !p.error.is_empty())
            .map(|p| format!("{}: {}", p.name, p.error))
            .collect();
        let text = if errs.is_empty() {
            "Подключённых аккаунтов умного дома пока нет. Авторизуйтесь в Яндекс Умном доме или Xiaomi Home в их плагинах и нажмите «Обновить».".to_string()
        } else {
            errs.join(" · ")
        };
        blocks.push(json!({ "type": "text", "text": text, "muted": errs.is_empty() }));
        blocks.push(json!({
            "type": "actions",
            "items": [{ "label": "↻ Обновить", "action": "refresh", "primary": true }]
        }));
        let mut out = json!({
            "title": "Мой дом",
            "subtitle": subtitle,
            "badge": badge,
            "accent": accent,
            "blocks": blocks
        });
        if supports_link && snap.ui_port >= 1024 {
            out["link"] = json!({ "label": "Панель", "port": snap.ui_port, "path": "/" });
        }
        return out;
    }

    // Блок 1: Фильтр комнат (до 5 кнопок + Обновить = 6)
    let mut rooms: Vec<String> = Vec::new();
    for d in &controllable {
        if !d.room.is_empty() && !rooms.contains(&d.room) {
            rooms.push(d.room.clone());
        }
    }
    if rooms.len() > 1 {
        let mut room_btns = Vec::new();
        room_btns.push(json!({
            "label": "Все",
            "action": "room-all",
            "payload": { "room": "" },
            "primary": active_room.is_empty()
        }));
        for r in rooms.iter().take(4) {
            room_btns.push(json!({
                "label": clip_chars(r, 14),
                "action": format!("r-{}", short_hash(r)),
                "payload": { "room": r },
                "primary": active_room == *r
            }));
        }
        room_btns.push(json!({
            "label": "↻",
            "action": "refresh"
        }));
        blocks.push(json!({ "type": "actions", "items": room_btns }));
    }

    // Блоки устройств: если ядро поддерживает `tiles` (PR #596), отдаём сетку плиток.
    // На стоковой 0.11.9 (без `tiles`) рендерим устройства как сетку кнопок `actions`
    // (заполняют всю ширину виджета в несколько колонок и не триггерят баг скролла `.sw` / `<input>`).
    let filtered: Vec<&Device> = controllable
        .iter()
        .copied()
        .filter(|d| active_room.is_empty() || d.room == active_room)
        .collect();

    let shown_count;
    if supports_tiles {
        let max_tiles = 24usize;
        let items: Vec<Value> = filtered
            .iter()
            .take(max_tiles)
            .map(|d| {
                let active = d.on == Some(true);
                let tone = if !d.online {
                    "bad"
                } else if active && matches!(d.kind.as_str(), "light" | "chandelier" | "strip") {
                    "warn"
                } else if active {
                    "acc"
                } else {
                    ""
                };
                let mut tile = json!({
                    "label": clip_chars(&d.name, 48),
                    "sub": clip_chars(&d.subtitle, 48),
                    "icon": tile_icon_for(&d.kind),
                    "active": active,
                    "offline": !d.online,
                    "action": format!("d-{}", short_hash(&d.id)),
                    "payload": { "checked": !active }
                });
                if !tone.is_empty() {
                    tile["tone"] = json!(tone);
                }
                if active_room.is_empty() && !d.room.is_empty() {
                    tile["badge"] = json!(clip_chars(&d.room, 12));
                }
                tile
            })
            .collect();
        shown_count = items.len();
        if !items.is_empty() {
            let block_title = if active_room.is_empty() {
                String::new()
            } else {
                clip_chars(&active_room, 48)
            };
            blocks.push(json!({
                "type": "tiles",
                "title": block_title,
                "compact": false,
                "items": items
            }));
        }
    } else {
        // Оставляем место под сценарии, счётчики и нижнюю ссылку (всего лимит ядра: 12 блоков).
        let reserve = usize::from(snap.scenarios.iter().any(|s| s.active))
            + usize::from(snap.devices.iter().any(|d| d.is_meter()))
            + usize::from(!supports_link && hub.ui_url().is_some());
        let max_action_blocks = 12usize.saturating_sub(blocks.len() + reserve).clamp(1, 4);
        let max_devices = max_action_blocks * 6;
        let to_show = &filtered[..filtered.len().min(max_devices)];
        shown_count = to_show.len();
        if !to_show.is_empty() {
            // Группируем по 3–4 кнопки на блок (до 6 только если устройств больше 4*max_action_blocks),
            // чтобы на широкой карточке не получалось «одинокой» 5-й кнопки, растянутой на всю строку.
            let max_per_block = if to_show.len() <= max_action_blocks * 4 {
                4
            } else {
                6
            };
            let num_blocks = to_show.len().div_ceil(max_per_block);
            let chunk_size = to_show.len().div_ceil(num_blocks);
            for chunk in to_show.chunks(chunk_size) {
                let items: Vec<Value> = chunk
                    .iter()
                    .map(|d| {
                        let active = d.on == Some(true);
                        json!({
                            "label": device_action_label(d),
                            "action": format!("d-{}", short_hash(&d.id)),
                            "payload": { "checked": !active },
                            "primary": active && d.online
                        })
                    })
                    .collect();
                blocks.push(json!({ "type": "actions", "items": items }));
            }
        }
    }

    // Блок сценариев (если есть активные)
    let active_scens: Vec<_> = snap.scenarios.iter().filter(|s| s.active).take(6).collect();
    if !active_scens.is_empty() && blocks.len() < 11 {
        let items: Vec<Value> = active_scens
            .iter()
            .map(|s| {
                json!({
                    "label": clip_chars(&format!("▶ {}", s.name), 36),
                    "action": format!("s-{}", short_hash(&s.id)),
                    "payload": { "id": s.id }
                })
            })
            .collect();
        blocks.push(json!({ "type": "actions", "items": items }));
    }

    // Компактная сводка счётчиков / климата, если влезло
    if blocks.len() < 11 {
        let mut quick_items: Vec<Value> = Vec::new();
        for d in snap.devices.iter().filter(|d| d.is_meter()) {
            if let Some(m) = d.metrics.first() {
                quick_items.push(json!({
                    "label": format!("{} {}", d.emoji(), d.name),
                    "value": format!("{} {}", m.value, m.unit).trim().to_string(),
                    "tone": if d.kind == "meter_hot" { "warn" } else { "acc" }
                }));
            }
        }
        if !quick_items.is_empty() {
            blocks.push(json!({ "type": "list", "items": quick_items }));
        }
    }

    // Нижняя строка с адресом полноценной панели с плитками (если нет нативной кнопки `link`)
    if !supports_link && blocks.len() < 12 {
        if let Some(url) = hub.ui_url() {
            let extra = if filtered.len() > shown_count {
                format!("Ещё {} устр. и плитки: {url}", filtered.len() - shown_count)
            } else {
                format!("Плитки и полные настройки: {url}")
            };
            blocks.push(json!({ "type": "text", "text": extra, "muted": true }));
        }
    }

    let mut out = json!({
        "title": "Мой дом",
        "subtitle": subtitle,
        "badge": badge,
        "accent": accent,
        "blocks": blocks
    });
    if supports_link && snap.ui_port >= 1024 {
        out["link"] = json!({ "label": "Панель", "port": snap.ui_port, "path": "/" });
    }
    out
}

fn render_sensors(snap: &HubSnapshot, hub: &Hub, supports_link: bool) -> Value {
    let mut rows: Vec<Value> = Vec::new();

    for d in &snap.devices {
        if d.is_meter() {
            if let Some(m) = d.metrics.first() {
                rows.push(json!({
                    "label": format!("{} {}", d.emoji(), d.name),
                    "hint": d.room,
                    "value": format!("{} {}", m.value, m.unit).trim().to_string(),
                    "tone": if d.kind == "meter_hot" { "warn" } else { "acc" }
                }));
            }
        }
    }

    for d in &snap.devices {
        if d.is_meter() || d.metrics.is_empty() {
            continue;
        }
        let summary: Vec<String> = d
            .metrics
            .iter()
            .filter(|m| m.key != "charging")
            .take(3)
            .map(|m| {
                if m.key == "battery" {
                    format!("🔋 {}%", m.value)
                } else if m.key == "water_level" {
                    format!("💧 {}%", m.value)
                } else if m.key == "pm25" {
                    format!("PM2.5 {}", m.value)
                } else {
                    format!("{}{}", m.value, m.unit)
                }
            })
            .collect();
        if !summary.is_empty() {
            rows.push(json!({
                "label": format!("{} {}", d.emoji(), d.name),
                "hint": d.room,
                "value": summary.join(" · "),
                "tone": if !d.online { "bad" } else { "ok" }
            }));
        }
    }

    let mut blocks = Vec::new();
    if rows.is_empty() {
        blocks.push(json!({
            "type": "text",
            "text": "Показаний датчиков пока нет.",
            "muted": true
        }));
    } else {
        rows.truncate(16);
        blocks.push(json!({ "type": "list", "items": rows }));
    }

    let mut out = json!({
        "title": "Счётчики и климат",
        "subtitle": if supports_link {
            String::new()
        } else {
            hub.ui_url().map(|u| format!("Полная панель: {u}")).unwrap_or_default()
        },
        "badge": format!("{} поз.", snap.devices.iter().filter(|d| !d.metrics.is_empty()).count()),
        "accent": "acc",
        "blocks": blocks
    });
    if supports_link && snap.ui_port >= 1024 {
        out["link"] = json!({ "label": "Панель", "port": snap.ui_port, "path": "/" });
    }
    out
}

pub fn handle_widget_action(hub: &Hub, params: &Value) -> Result<Value, String> {
    let widget_id = params
        .get("id")
        .or_else(|| params.get("widget"))
        .and_then(Value::as_str)
        .unwrap_or("hub");
    let action = params.get("action").and_then(Value::as_str).unwrap_or("");
    let payload = params.get("payload").cloned().unwrap_or(Value::Null);

    let message = if action == "refresh" {
        let snap = hub.refresh_all();
        format!("Обновлено: {} устр.", snap.devices.len())
    } else if action == "room-all" {
        hub.set_widget_room(String::new());
        "Показаны все комнаты".into()
    } else if action.starts_with("r-") {
        let room = payload
            .get("room")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        hub.set_widget_room(room.clone());
        if room.is_empty() {
            "Показаны все комнаты".into()
        } else {
            format!("Комната: {room}")
        }
    } else if let Some(hash) = action.strip_prefix("d-") {
        let snap = hub.snapshot();
        let dev = snap
            .devices
            .iter()
            .find(|d| short_hash(&d.id) == hash)
            .cloned()
            .ok_or("Устройство не найдено — нажмите обновить")?;
        let checked = payload
            .get("checked")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| !dev.on.unwrap_or(false));
        let (msg, _) = hub.control(&ControlRequest {
            id: dev.id,
            cmd: "power".into(),
            value: json!(checked),
            instance: String::new(),
        })?;
        msg
    } else if let Some(hash) = action.strip_prefix("s-") {
        let sid = payload
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                hub.snapshot()
                    .scenarios
                    .into_iter()
                    .find(|s| short_hash(&s.id) == hash)
                    .map(|s| s.id)
            })
            .ok_or("Сценарий не найден")?;
        hub.run_scenario(&sid)?
    } else {
        return Err(format!("Неизвестное действие «{action}»"));
    };

    let mut next_params = json!({ "id": widget_id });
    if let Some(caps) = params.get("capabilities") {
        next_params["capabilities"] = caps.clone();
    }
    let mut view = render_widget(hub, &next_params)?;
    if let Some(obj) = view.as_object_mut() {
        obj.insert("message".into(), json!(clip_chars(&message, 195)));
    }
    Ok(view)
}

fn format_provider_brief(p: &ProviderStatus, updated_at: u64) -> String {
    if !p.error.is_empty() {
        return format!("{} (ошибка)", p.name);
    }
    if updated_at == 0 {
        return format!("{} (синхронизация…)", p.name);
    }
    if p.scenario_count > 0 {
        format!("{} ({} устр., {} сцен.)", p.name, p.device_count, p.scenario_count)
    } else {
        format!("{} ({} устр.)", p.name, p.device_count)
    }
}

fn format_provider_row_status(p: &ProviderStatus, updated_at: u64) -> String {
    if !p.error.is_empty() {
        return format!("Ошибка: {}", clip_chars(&p.error, 70));
    }
    if updated_at == 0 {
        return "Синхронизация…".into();
    }
    if p.scenario_count > 0 {
        format!(
            "Синхронизирован · {} устр., {} сцен.",
            p.device_count, p.scenario_count
        )
    } else {
        format!("Синхронизирован · {} устр.", p.device_count)
    }
}

/// Быстрый живой статус в карточке плагина (`panel.state`, опрашивается панелью каждые 5 с,
/// таймаут ядра — 2 с, поэтому всегда читаем кэш мгновенно без сетевых запросов).
pub fn render_panel_state(hub: &Hub) -> Value {
    let snap = hub.snapshot();
    let connected: Vec<String> = snap
        .providers
        .iter()
        .filter(|p| p.connected)
        .map(|p| format_provider_brief(p, snap.updated_at))
        .collect();

    let prov_part = if connected.is_empty() {
        "Подключённых провайдеров пока нет (настройте Яндекс Умный дом, Xiaomi Home или Home Assistant в их плагинах).".to_string()
    } else {
        format!("Синхронизированы: {}.", connected.join(", "))
    };

    let panel_part = match hub.ui_url() {
        Some(url) => {
            if snap.updated_at > 0 {
                format!(
                    " Всего: {} устр., {} сцен. Панель: {url}/",
                    snap.devices.len(),
                    snap.scenarios.len()
                )
            } else {
                format!(" Панель: {url}/")
            }
        }
        None => " Веб-панель отключена (ui_port=0).".into(),
    };

    let msg = clip_chars(&format!("{prov_part}{panel_part}"), 490);
    json!({
        "message": msg,
        "visible": ["refresh", "status"]
    })
}

pub fn handle_card_action(hub: &Hub, params: &Value) -> Result<Value, String> {
    let action = params.get("action").and_then(Value::as_str).unwrap_or("");
    match action {
        "refresh" => {
            let snap = hub.refresh_all();
            let active: Vec<String> = snap
                .providers
                .iter()
                .filter(|p| p.connected)
                .map(|p| format_provider_brief(p, snap.updated_at))
                .collect();
            let prov_txt = if active.is_empty() {
                "нет подключённых провайдеров".into()
            } else {
                active.join(", ")
            };
            let url_note = hub
                .ui_url()
                .map(|u| format!(" · Панель: {u}/"))
                .unwrap_or_default();
            let msg = clip_chars(
                &format!(
                    "Синхронизировано ({prov_txt}) · всего {} устр.{url_note}",
                    snap.devices.len()
                ),
                490,
            );
            Ok(json!({
                "message": msg,
                "visible": ["refresh", "status"]
            }))
        }
        "status" => {
            let mut snap = hub.snapshot();
            if snap.updated_at == 0 {
                snap = hub.refresh_all();
            }
            let url = hub
                .ui_url()
                .map(|u| format!("{u}/"))
                .unwrap_or_else(|| "веб-панель отключена (ui_port=0)".into());
            let provs: Vec<String> = snap
                .providers
                .iter()
                .filter(|p| p.connected)
                .map(|p| {
                    let src = if p.source_label.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", p.source_label)
                    };
                    format!("{}{src}", format_provider_brief(p, snap.updated_at))
                })
                .collect();
            let prov_txt = if provs.is_empty() {
                "нет подключённых провайдеров".into()
            } else {
                provs.join("; ")
            };
            let msg = clip_chars(
                &format!("Панель всех устройств: {url} · Провайдеры: {prov_txt}"),
                490,
            );
            Ok(json!({
                "message": msg,
                "visible": ["refresh", "status"]
            }))
        }
        _ => Err(format!("Неизвестное действие карточки: {action}")),
    }
}

/// Живая страница плагина (`/plugins/smarthome-hub` -> `panel.page.render`):
/// заполняет таблицу `synced_providers` ссылкой на страницу всех устройств (строка 1)
/// и всеми подключёнными/синхронизированными провайдерами с кликабельной кнопкой ↗.
pub fn render_live_page(hub: &Hub, params: &Value) -> Value {
    hub.wait_initial_ready(Duration::from_millis(2500));
    let snap = hub.snapshot();

    // Если пользователь ввёл новый порт в форме, показываем превью для него
    let effective_port = params
        .get("values")
        .and_then(|v| v.get("ui_port"))
        .and_then(Value::as_u64)
        .filter(|&p| p == 0 || (1024..=65535).contains(&p))
        .map(|p| p as u16)
        .unwrap_or(snap.ui_port);

    let base_url = hub.ui_url_for_port(effective_port);

    let mut rows: Vec<Value> = Vec::new();
    if let Some(ref url) = base_url {
        let full_url = format!("{url}/");
        let summary = if snap.updated_at == 0 {
            format!("Синхронизация… · {full_url}")
        } else if snap.scenarios.is_empty() {
            format!("{} устр. · {full_url}", snap.devices.len())
        } else {
            format!(
                "{} устр., {} сцен. · {full_url}",
                snap.devices.len(),
                snap.scenarios.len()
            )
        };
        rows.push(json!({
            "name": "Все устройства — панель «Мой дом»",
            "source": "Веб-страница плагина",
            "summary": summary,
            "url": full_url
        }));
    }

    let mut connected_count = 0usize;
    for p in snap.providers.iter().filter(|p| p.connected) {
        connected_count += 1;
        let url = base_url
            .as_ref()
            .map(|u| format!("{u}/?provider={}", p.id))
            .unwrap_or_default();
        let source = if p.source_label.is_empty() {
            "Аккаунт YaJarvis".to_string()
        } else {
            p.source_label.clone()
        };
        rows.push(json!({
            "name": p.name,
            "source": source,
            "summary": format_provider_row_status(p, snap.updated_at),
            "url": url
        }));
    }

    let table_hint = match (&base_url, connected_count) {
        (Some(url), n) if n > 0 => format!(
            "Нажмите значок ↗ справа от первой строки, чтобы открыть страницу со всеми устройствами ({url}/), или ↗ у конкретного провайдера для фильтра. Синхронизировано провайдеров: {n}."
        ),
        (Some(url), _) => format!(
            "Подключённых провайдеров пока не найдено. Авторизуйтесь в плагинах Яндекс Умный дом, Xiaomi Home или Home Assistant и нажмите «Синхронизировать провайдеры». Адрес веб-панели: {url}/"
        ),
        (None, n) if n > 0 => format!(
            "Синхронизировано провайдеров: {n}. Чтобы появилась кликабельная ссылка на страницу со всеми устройствами, задайте порт веб-панели (например 8095) в «Настройки панели» ниже."
        ),
        (None, _) => "Подключённых провайдеров не найдено, а веб-панель отключена (ui_port=0).".into(),
    };

    let url_hint = match &base_url {
        Some(url) => format!(
            "Локальная страница «Мой дом» на колонке: {url}/ (0 — отключить веб-панель)"
        ),
        None => "Веб-панель выключена. Укажите порт (например 8095), чтобы открыть плитки устройств в браузере.".into(),
    };

    json!({
        "fields": {
            "synced_providers": {
                "hint": clip_chars(&table_hint, 395),
                "value": rows
            },
            "ui_port": {
                "hint": clip_chars(&url_hint, 395)
            }
        }
    })
}

fn clip_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max && max > 1 {
        out.pop();
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DisplayPrefs, HubSnapshot, ProviderStatus, Scenario};

    fn sample_hub() -> std::sync::Arc<Hub> {
        let dev = Device {
            id: "yandex:lamp1".into(),
            provider: "yandex".into(),
            provider_label: "Яндекс".into(),
            external_id: "lamp1".into(),
            name: "Люстра".into(),
            room: "Гостиная".into(),
            kind: "chandelier".into(),
            online: true,
            on: Some(true),
            paused: None,
            controllable: true,
            can_toggle: true,
            can_pause: false,
            can_dock: false,
            brightness: Some(80),
            temp_k: None,
            target_temp: None,
            temp_min: None,
            temp_max: None,
            temp_step: None,
            mode_instance: None,
            mode: None,
            modes: vec![],
            toggles: vec![],
            metrics: vec![],
            subtitle: "Яркость 80%".into(),
            linked_providers: vec!["Xiaomi".into()],
            meta: Value::Null,
        };
        let snap = HubSnapshot {
            devices: vec![dev],
            scenarios: vec![Scenario {
                id: "yandex:s1".into(),
                provider: "yandex".into(),
                provider_label: "Яндекс".into(),
                external_id: "s1".into(),
                name: "Спокойной ночи".into(),
                active: true,
            }],
            providers: vec![
                ProviderStatus {
                    id: "yandex".into(),
                    name: "Яндекс Умный дом".into(),
                    connected: true,
                    device_count: 15,
                    scenario_count: 5,
                    error: String::new(),
                    source_label: "Плагин «Яндекс Умный дом» v1.2.0".into(),
                    plugin_installed: true,
                    plugin_enabled: true,
                },
                ProviderStatus {
                    id: "xiaomi".into(),
                    name: "Xiaomi Home".into(),
                    connected: true,
                    device_count: 10,
                    scenario_count: 0,
                    error: String::new(),
                    source_label: "Плагин «Xiaomi Home» v1.0.3".into(),
                    plugin_installed: true,
                    plugin_enabled: true,
                },
                ProviderStatus {
                    id: "homeassistant".into(),
                    name: "Home Assistant".into(),
                    connected: false,
                    device_count: 0,
                    scenario_count: 0,
                    error: String::new(),
                    source_label: "Аккаунт YaJarvis".into(),
                    plugin_installed: false,
                    plugin_enabled: false,
                },
            ],
            updated_at: 1700000000,
            speaker_ip: "192.0.2.10".into(),
            jarvis_port: 8088,
            jarvis_https: true,
            ui_port: 8095,
            prefs: DisplayPrefs::default(),
        };
        Hub::from_test_snapshot(snap)
    }

    #[test]
    fn live_page_returns_panel_link_and_only_connected_providers() {
        let hub = sample_hub();
        let page = render_live_page(&hub, &json!({}));
        let rows = page["fields"]["synced_providers"]["value"]
            .as_array()
            .expect("synced_providers rows");
        // 1 main panel row + 2 connected providers (Home Assistant is disconnected -> excluded)
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["url"], "http://192.0.2.10:8095/");
        assert_eq!(rows[1]["name"], "Яндекс Умный дом");
        assert_eq!(rows[1]["source"], "Плагин «Яндекс Умный дом» v1.2.0");
        assert_eq!(rows[1]["url"], "http://192.0.2.10:8095/?provider=yandex");
        assert_eq!(rows[2]["name"], "Xiaomi Home");
        assert_eq!(rows[2]["url"], "http://192.0.2.10:8095/?provider=xiaomi");
    }

    #[test]
    fn panel_state_respects_500_char_limit_and_lists_visible_actions() {
        let hub = sample_hub();
        let state = render_panel_state(&hub);
        let msg = state["message"].as_str().unwrap();
        assert!(msg.chars().count() <= 500);
        assert!(msg.contains("Яндекс Умный дом"));
        assert!(msg.contains("Xiaomi Home"));
        assert!(msg.contains("http://192.0.2.10:8095/"));
        assert_eq!(state["visible"], json!(["refresh", "status"]));
    }

    #[test]
    fn widget_supports_pr596_tiles_and_link_and_stock_fallback() {
        let hub = sample_hub();
        let stock = render_widget(&hub, &json!({ "id": "hub" })).unwrap();
        assert!(stock.get("link").is_none());
        let stock_blocks = stock["blocks"].as_array().unwrap();
        // На стоковой 0.11.9 не должно быть `toggle` (обходим баг скролла `.sw` + `<input>`),
        // устройства отдаются кнопками `actions`.
        assert!(!stock_blocks.iter().any(|b| b["type"] == "toggle"));
        assert!(stock_blocks.iter().any(|b| {
            b["type"] == "actions"
                && b["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|it| it["action"].as_str().unwrap_or("").starts_with("d-"))
        }));

        let modern = render_widget(
            &hub,
            &json!({ "id": "hub", "capabilities": ["tiles", "link"] }),
        )
        .unwrap();
        assert_eq!(modern["link"]["port"], 8095);
        assert_eq!(modern["link"]["path"], "/");
        let tile_block = modern["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["type"] == "tiles")
            .expect("tiles block");
        let first_tile = &tile_block["items"][0];
        assert_eq!(first_tile["label"], "Люстра");
        assert_eq!(first_tile["sub"], "Яркость 80%");
        assert_eq!(first_tile["badge"], "Гостиная");
        assert_eq!(first_tile["icon"], "sun");
        assert_eq!(first_tile["offline"], false);
        assert_eq!(first_tile["active"], true);
    }
}
