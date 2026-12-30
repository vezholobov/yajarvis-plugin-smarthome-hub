//! Плагин YaJarvis «Мой дом» (smarthome-hub): агрегатор умных устройств
//! (Яндекс Умный дом, Xiaomi Home, Home Assistant, Smart Life, Zigbee) с живой страницей
//! подключённых провайдеров, встроенной тёмной веб-панелью и виджетами главной страницы.

mod http_client;
mod hub;
mod model;
mod providers;
mod secrets;
mod webui;
mod widget;

use hub::{Hub, PluginConfig};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PROTOCOL_API: u64 = 2;
const MAX_FRAME: usize = 4 << 20;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--probe") {
        run_probe();
        return;
    }
    if let Err(e) = serve_rpc() {
        eprintln!("[smarthome-hub] RPC завершился: {e}");
    }
}

/// Диагностический режим запуска из консоли: проверка чтения аккаунтов, провайдеров и живой страницы.
fn run_probe() {
    let hub = Hub::new(PluginConfig::default());
    let snap = hub.refresh_all();
    println!(
        "=== Panel ===\n  speaker_ip={} jarvis_port={} jarvis_https={} ui_port={}",
        snap.speaker_ip, snap.jarvis_port, snap.jarvis_https, snap.ui_port
    );
    println!("=== Providers ===");
    for p in &snap.providers {
        println!(
            "  {} ({}): connected={}, src={:?}, installed={}, enabled={}, devices={}, scenarios={}, err={:?}",
            p.name,
            p.id,
            p.connected,
            p.source_label,
            p.plugin_installed,
            p.plugin_enabled,
            p.device_count,
            p.scenario_count,
            p.error
        );
    }
    println!("=== Devices ({}) ===", snap.devices.len());
    for d in &snap.devices {
        println!(
            "  [{}] {} {} | room={:?} | kind={} | online={} | on={:?} | sub={:?} | linked={:?}",
            d.provider_label,
            d.emoji(),
            d.name,
            d.room,
            d.kind,
            d.online,
            d.on,
            d.subtitle,
            d.linked_providers
        );
    }
    println!("=== Scenarios ({}) ===", snap.scenarios.len());
    for s in &snap.scenarios {
        println!("  [{}] {} (active={})", s.provider_label, s.name, s.active);
    }
    println!(
        "=== panel.state ===\n{}",
        serde_json::to_string_pretty(&widget::render_panel_state(&hub)).unwrap_or_default()
    );
    println!(
        "=== panel.page.render ===\n{}",
        serde_json::to_string_pretty(&widget::render_live_page(&hub, &json!({})))
            .unwrap_or_default()
    );
}

fn build_reply_frame(id: Option<u64>, reply: Result<Value, String>) -> Value {
    match (id, reply) {
        (Some(id), Ok(v)) => json!({ "id": id, "result": v }),
        (Some(id), Err(e)) => json!({ "id": id, "error": e }),
        (None, Ok(v)) => json!({ "result": v }),
        (None, Err(e)) => json!({ "error": e }),
    }
}

fn write_locked(out: &Mutex<io::Stdout>, frame: &Value) -> io::Result<()> {
    let mut guard = out.lock().unwrap();
    write_frame(&mut *guard, frame)
}

fn serve_rpc() -> io::Result<()> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let output = Arc::new(Mutex::new(io::stdout()));

    let Some(init) = read_frame(&mut input)? else {
        return Ok(());
    };
    let init_id = init.get("id").and_then(Value::as_u64);
    let requested_api = init["params"]["api"].as_u64();
    let negotiated_api = match requested_api {
        Some(2) => PROTOCOL_API,
        Some(1) => 1,
        _ => {
            let _ = write_locked(
                &output,
                &build_reply_frame(init_id, Err("Неподдерживаемая версия протокола плагина".into())),
            );
            return Ok(());
        }
    };
    if init["method"] != "init" {
        let _ = write_locked(
            &output,
            &build_reply_frame(init_id, Err("Ожидался метод init".into())),
        );
        return Ok(());
    }

    let mut cfg = PluginConfig::default();
    if let Some(settings) = init["params"]["settings"].as_object() {
        cfg.apply_settings(settings);
    }
    let ui_port = cfg.ui_port;
    let hub = Hub::new(cfg);
    let stop = Arc::new(AtomicBool::new(false));

    // Отвечаем на init немедленно (таймаут ядра 5 с), первый опрос устройств идёт в фоне.
    write_locked(
        &output,
        &build_reply_frame(init_id, Ok(json!({ "api": negotiated_api, "tools": [] }))),
    )?;

    // Поднимаем встроенный LAN HTTP-сервер панели «Мой дом»
    webui::start_server(hub.clone(), ui_port, stop.clone());

    // Фоновый цикл обновления состояния устройств
    {
        let hub_bg = hub.clone();
        let stop_bg = stop.clone();
        std::thread::spawn(move || {
            let _ = hub_bg.refresh_all();
            while !stop_bg.load(Ordering::Relaxed) {
                let sec = hub_bg.config().refresh_sec.clamp(15, 600);
                for _ in 0..(sec * 4) {
                    if stop_bg.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                if !stop_bg.load(Ordering::Relaxed) {
                    let _ = hub_bg.refresh_all();
                }
            }
        });
    }

    while let Some(call) = read_frame(&mut input)? {
        // В api: 2 кадр без `method` — ответ на исходящий вызов плагина; игнорируем его.
        let Some(method) = call.get("method").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let call_id = call.get("id").and_then(Value::as_u64);
        let params = call.get("params").cloned().unwrap_or(Value::Null);

        match method.as_str() {
            "shutdown" => {
                stop.store(true, Ordering::Relaxed);
                let _ = write_locked(&output, &build_reply_frame(call_id, Ok(Value::Null)));
                break;
            }
            "configure" => {
                if let Some(settings) = params.as_object() {
                    hub.update_settings(settings);
                }
                write_locked(&output, &build_reply_frame(call_id, Ok(Value::Null)))?;
            }
            "panel.state" => {
                // Мгновенный неблокирующий ответ из кэша (таймаут ядра 2 с)
                let reply = Ok(widget::render_panel_state(&hub));
                write_locked(&output, &build_reply_frame(call_id, reply))?;
            }
            _ if negotiated_api >= 2 && call_id.is_some() => {
                // В api: 2 обрабатываем потенциально долгие запросы в отдельном потоке,
                // чтобы медленный облачный refresh не блокировал `panel.state` (2 с таймаут).
                let hub_c = hub.clone();
                let out_c = output.clone();
                std::thread::spawn(move || {
                    let reply = dispatch_method(&hub_c, &method, &params);
                    let _ = write_locked(&out_c, &build_reply_frame(call_id, reply));
                });
            }
            _ => {
                let reply = dispatch_method(&hub, &method, &params);
                write_locked(&output, &build_reply_frame(call_id, reply))?;
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    Ok(())
}

fn dispatch_method(hub: &Hub, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "panel.widget.render" => widget::render_widget(hub, params),
        "panel.widget.action" => widget::handle_widget_action(hub, params),
        "panel.action" => widget::handle_card_action(hub, params),
        "panel.page.render" => Ok(widget::render_live_page(hub, params)),
        "panel.state" => Ok(widget::render_panel_state(hub)),
        _ => Err(format!("Метод «{method}» не поддерживается")),
    }
}

fn read_frame(r: &mut impl Read) -> io::Result<Option<Value>> {
    let mut len_buf = [0u8; 4];
    match r.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid plugin frame length",
        ));
    }
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)?;
    let val: Value = serde_json::from_slice(&data)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(Some(val))
}

fn write_frame(w: &mut impl Write, val: &Value) -> io::Result<()> {
    let data = serde_json::to_vec(val)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if data.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Plugin frame too large",
        ));
    }
    w.write_all(&(data.len() as u32).to_le_bytes())?;
    w.write_all(&data)?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn api2_frame_roundtrip_preserves_id() {
        let mut buf = Vec::new();
        let req = build_reply_frame(Some(7), Ok(json!({ "api": 2, "tools": [] })));
        write_frame(&mut buf, &req).unwrap();
        let mut cursor = Cursor::new(buf);
        let decoded = read_frame(&mut cursor).unwrap().unwrap();
        assert_eq!(decoded["id"], 7);
        assert_eq!(decoded["result"]["api"], 2);
        assert_eq!(decoded["result"]["tools"], json!([]));
    }
}
