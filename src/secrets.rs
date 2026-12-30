//! Чтение и расшифровка уже авторизованных аккаунтов из YaJarvis (settings.json + secrets.key)
//! и метаданных установленных плагинов умного дома (plugins.json + plugins/<id>/plugin.json).
//! Секреты расшифровываются только в памяти процесса и никогда не отдаются наружу или в логи.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const KEY_FILE: &str = "secrets.key";
const PREFIX: &str = "enc:v1:";
const TAG_LEN: usize = 16;

#[derive(Clone, Default)]
pub struct XiaomiAuth {
    pub user_id: String,
    pub cuser_id: String,
    pub ssecurity: String,
    #[allow(dead_code)]
    pub pass_token: String,
    pub service_token: String,
    pub region: String,
}

impl XiaomiAuth {
    pub fn signed_in(&self) -> bool {
        !self.user_id.is_empty() && !self.ssecurity.is_empty() && !self.service_token.is_empty()
    }

    pub fn regions(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .region
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if out.is_empty() {
            out.push("ru".into());
            out.push("cn".into());
        }
        out
    }
}

#[derive(Clone, Default)]
pub struct HaAuth {
    pub url: String,
    pub token: String,
}

impl HaAuth {
    pub fn configured(&self) -> bool {
        !self.url.trim().is_empty() && !self.token.trim().is_empty()
    }
}

/// Информация о плагине-источнике умного дома в YaJarvis (только публичные метаданные, без секретов).
#[derive(Clone, Debug, Default)]
pub struct PluginSourceInfo {
    pub installed: bool,
    pub enabled: bool,
    pub plugin_name: String,
    pub plugin_version: String,
}

impl PluginSourceInfo {
    pub fn format_source(&self, fallback_name: &str) -> String {
        let title = if self.plugin_name.is_empty() {
            fallback_name
        } else {
            &self.plugin_name
        };
        if self.installed {
            let ver = if self.plugin_version.is_empty() {
                String::new()
            } else {
                format!(" v{}", self.plugin_version)
            };
            if self.enabled {
                format!("Плагин «{title}»{ver}")
            } else {
                format!("Плагин «{title}»{ver} (выключен)")
            }
        } else {
            "Аккаунт YaJarvis".into()
        }
    }
}

#[derive(Clone, Default)]
pub struct Credentials {
    pub jarvis_dir: PathBuf,
    pub jarvis_port: u16,
    pub jarvis_https: bool,
    pub yandex_token: Option<String>,
    pub xiaomi: Option<XiaomiAuth>,
    pub home_assistant: Option<HaAuth>,
    pub tuya_connected: bool,
    pub zigbee_device_count: usize,
    /// Ключ — id провайдера (`yandex`, `xiaomi`, `homeassistant`, `smartlife`).
    pub plugin_sources: HashMap<String, PluginSourceInfo>,
}

impl Credentials {
    pub fn source_info(&self, provider_id: &str) -> PluginSourceInfo {
        self.plugin_sources
            .get(provider_id)
            .cloned()
            .unwrap_or_default()
    }
}

struct SecretBox {
    key: [u8; 32],
}

impl SecretBox {
    fn open(dir: &Path) -> Option<Self> {
        let text = fs::read_to_string(dir.join(KEY_FILE)).ok()?;
        let hex = text.trim();
        if hex.len() != 64 {
            return None;
        }
        let mut key = [0u8; 32];
        for i in 0..32 {
            key[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self { key })
    }

    fn decrypt_str(&self, stored: &str) -> Option<String> {
        let b64 = stored.strip_prefix(PREFIX)?;
        let raw = URL_SAFE_NO_PAD.decode(b64).ok()?;
        if raw.len() < NONCE_LEN + TAG_LEN {
            return None;
        }
        let (nonce_bytes, ct) = raw.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce_bytes.try_into().ok()?;
        let mut buf = ct.to_vec();
        let aead = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &self.key).ok()?);
        let plain = aead
            .open_in_place(Nonce::assume_unique_for_key(nonce), Aad::empty(), &mut buf)
            .ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }
}

fn decode_val(sb: Option<&SecretBox>, v: Option<&Value>) -> String {
    let Some(s) = v.and_then(Value::as_str) else {
        return String::new();
    };
    let s = s.trim();
    if s.starts_with(PREFIX) {
        sb.and_then(|b| b.decrypt_str(s)).unwrap_or_default()
    } else {
        s.to_string()
    }
}

/// Найти рабочий каталог jarvisd (`/data/opt/jarvisd` или на 3 уровня выше бинарника плагина).
pub fn detect_jarvis_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        // .../jarvisd/plugins/<id>/plugin -> parent x3 = .../jarvisd
        if let Some(p) = exe.parent().and_then(|p| p.parent()).and_then(|p| p.parent()) {
            if p.join("settings.json").is_file() {
                return p.to_path_buf();
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        // .../jarvisd/plugins/<id>/data -> parent x3 = .../jarvisd
        for up in [2, 3, 4] {
            let mut cur = cwd.as_path();
            let mut ok = true;
            for _ in 0..up {
                if let Some(p) = cur.parent() {
                    cur = p;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok && cur.join("settings.json").is_file() {
                return cur.to_path_buf();
            }
        }
    }
    PathBuf::from("/data/opt/jarvisd")
}

/// Определить порт веб-панели YaJarvis (например 8088 на Стрит или 8080 на Мини 1).
fn detect_jarvis_port(dir: &Path, settings: &Value) -> u16 {
    if let Some(p) = settings.get("port").and_then(Value::as_u64) {
        if (1..=65535).contains(&p) {
            return p as u16;
        }
    }
    // Проверяем аргументы jarvisd.sh как подсказку
    if let Ok(sh) = fs::read_to_string(dir.join("jarvisd.sh")) {
        for tok in sh.split_whitespace() {
            if let Some(rest) = tok.strip_prefix("--port=").or_else(|| tok.strip_prefix("PORT=")) {
                if let Ok(p) = rest.trim_matches('"').parse::<u16>() {
                    return p;
                }
            }
        }
    }
    // Проверяем открытый локальный порт: 8088 (Стрит) или 8080 (Мини 1)
    for port in [8088u16, 8080u16] {
        if std::net::TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::time::Duration::from_millis(120),
        )
        .is_ok()
        {
            return port;
        }
    }
    8080
}

/// Считать публичный статус установленных плагинов-провайдеров из plugins.json и их manifest-файлов.
fn load_plugin_sources(dir: &Path) -> HashMap<String, PluginSourceInfo> {
    let mut map = HashMap::new();
    let plugins_json: Value = fs::read_to_string(dir.join("plugins.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);

    let known = [
        ("yandex", "yandexhome"),
        ("xiaomi", "xiaomi"),
        ("homeassistant", "homeassistant"),
        ("smartlife", "smartlife"),
    ];

    for (provider_id, plugin_id) in known {
        let manifest_path = dir.join("plugins").join(plugin_id).join("plugin.json");
        let manifest: Option<Value> = fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok());
        let state = plugins_json.get(plugin_id).and_then(Value::as_object);
        let removed = state
            .and_then(|o| o.get("removed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let installed = manifest.is_some() && !removed;
        let enabled = if !installed {
            false
        } else {
            state
                .and_then(|o| o.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true)
        };
        let plugin_name = manifest
            .as_ref()
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let plugin_version = manifest
            .as_ref()
            .and_then(|m| m.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        map.insert(
            provider_id.to_string(),
            PluginSourceInfo {
                installed,
                enabled,
                plugin_name,
                plugin_version,
            },
        );
    }
    map
}

/// Проверить количество встроенных Zigbee-устройств в `<jarvis_dir>/home-devices.json`.
fn count_zigbee_devices(dir: &Path) -> usize {
    let Ok(raw) = fs::read_to_string(dir.join("home-devices.json")) else {
        return 0;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return 0;
    };
    val.get("devices")
        .and_then(Value::as_object)
        .map(|m| m.len())
        .unwrap_or(0)
}

pub fn load_credentials() -> Credentials {
    let dir = detect_jarvis_dir();
    let plugin_sources = load_plugin_sources(&dir);
    let zigbee_device_count = count_zigbee_devices(&dir);

    let raw = match fs::read_to_string(dir.join("settings.json")) {
        Ok(s) => s,
        Err(_) => {
            return Credentials {
                jarvis_dir: dir,
                jarvis_port: 8080,
                jarvis_https: false,
                zigbee_device_count,
                plugin_sources,
                ..Default::default()
            }
        }
    };
    let settings: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let sb = SecretBox::open(&dir);

    let yandex_raw = decode_val(sb.as_ref(), settings.get("yandex_token"));
    let yandex_token = if yandex_raw.is_empty() {
        None
    } else {
        Some(yandex_raw)
    };

    let xiaomi = settings.get("xiaomi").and_then(Value::as_object).and_then(|m| {
        let auth = XiaomiAuth {
            user_id: decode_val(sb.as_ref(), m.get("user_id")),
            cuser_id: decode_val(sb.as_ref(), m.get("cuser_id")),
            ssecurity: decode_val(sb.as_ref(), m.get("ssecurity")),
            pass_token: decode_val(sb.as_ref(), m.get("pass_token")),
            service_token: decode_val(sb.as_ref(), m.get("service_token")),
            region: decode_val(sb.as_ref(), m.get("region")),
        };
        auth.signed_in().then_some(auth)
    });

    let home_assistant = settings
        .get("home_assistant")
        .and_then(Value::as_object)
        .and_then(|m| {
            let auth = HaAuth {
                url: decode_val(sb.as_ref(), m.get("url")).trim_end_matches('/').to_string(),
                token: decode_val(sb.as_ref(), m.get("token")),
            };
            auth.configured().then_some(auth)
        });

    let tuya_connected = settings
        .get("tuya")
        .and_then(Value::as_object)
        .is_some_and(|m| {
            (!decode_val(sb.as_ref(), m.get("endpoint")).is_empty()
                && !decode_val(sb.as_ref(), m.get("refresh_token")).is_empty())
                || !decode_val(sb.as_ref(), m.get("access_token")).is_empty()
                || !decode_val(sb.as_ref(), m.get("uid")).is_empty()
        });

    let jarvis_port = detect_jarvis_port(&dir, &settings);
    let jarvis_https = settings
        .get("https_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Credentials {
        jarvis_dir: dir,
        jarvis_port,
        jarvis_https,
        yandex_token,
        xiaomi,
        home_assistant,
        tuya_connected,
        zigbee_device_count,
        plugin_sources,
    }
}

/// Определить LAN IP колонки (без внешнего трафика — через UDP connect к роутеру/DNS).
pub fn detect_lan_ip() -> String {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        for target in ["192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
            if sock.connect(target).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    let ip = addr.ip().to_string();
                    if !ip.starts_with("127.") && ip != "0.0.0.0" {
                        return ip;
                    }
                }
            }
        }
    }
    "127.0.0.1".into()
}
