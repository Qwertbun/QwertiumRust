#![forbid(unsafe_code)]

#[cfg(any(windows, target_os = "linux"))]
use sha2::{Digest, Sha256};
use tokio::sync::OnceCell;

pub const VERSION: &str = "v6";
#[cfg(any(windows, target_os = "linux"))]
const LEGACY_HASH_PREFIX: &str = "v1";

pub async fn fingerprint() -> Option<&'static str> {
    static CACHED: OnceCell<Option<String>> = OnceCell::const_new();
    CACHED
        .get_or_init(|| async {
            tokio::time::timeout(std::time::Duration::from_secs(5), collect())
                .await
                .ok()
                .flatten()
        })
        .await
        .as_deref()
}

#[cfg(any(windows, target_os = "linux"))]
fn digest(values: [&str; 8]) -> Option<String> {
    let names = [
        "system_uuid",
        "system_serial",
        "baseboard_serial",
        "bios_serial",
        "cpu_brand",
        "cpu_vendor",
        "uuid_hardware",
        "uuid_os",
    ];
    let parts: Vec<_> = names
        .into_iter()
        .zip(values)
        .filter_map(|(name, value)| {
            let value = value
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            let invalid = [
                "",
                "unknown",
                "none",
                "null",
                "n/a",
                "not applicable",
                "to be filled by o.e.m.",
                "to be filled by oem",
                "default string",
                "system serial number",
            ];
            (!invalid.contains(&value.as_str())).then(|| format!("{name}:{value}"))
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let payload = format!("{LEGACY_HASH_PREFIX}|{}", parts.join("|"));
    Some(hex::encode(Sha256::digest(payload.as_bytes())))
}

#[cfg(windows)]
async fn collect() -> Option<String> {
    use std::collections::HashMap;
    use winreg::{
        RegKey,
        enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
    };
    use wmi::{Variant, WMIConnection};

    async fn query(connection: &WMIConnection, sql: &str) -> Option<HashMap<String, Variant>> {
        connection
            .async_raw_query::<HashMap<String, Variant>>(sql)
            .await
            .ok()?
            .into_iter()
            .next()
    }
    fn value<'a>(row: &'a HashMap<String, Variant>, field: &str) -> &'a str {
        match row.get(field) {
            Some(Variant::String(value)) => value.trim(),
            _ => "",
        }
    }
    fn clean(value: &str) -> &str {
        let lower = value.to_lowercase();
        if lower.contains("o.e.m.") || lower.contains("default string") || lower == "default" {
            ""
        } else {
            value
        }
    }
    // Match systeminformation's Windows CPU brand transformation before hashing.
    fn brand(value: &str) -> Option<String> {
        let mut value = value.split('@').next()?.to_owned();
        for (pattern, replacement) in [
            (r"\(R\)+", "®"),
            (r"\(TM\)+", "™"),
            (r"\(C\)+", "©"),
            (r"CPU+", ""),
        ] {
            value = regex::Regex::new(pattern)
                .ok()?
                .replace_all(&value, replacement)
                .into_owned();
        }
        Some(
            value
                .split_whitespace()
                .skip(1)
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    let connection = WMIConnection::new().ok()?;
    let (system, board, bios, cpu) = tokio::join!(
        query(
            &connection,
            "SELECT UUID, IdentifyingNumber FROM Win32_ComputerSystemProduct"
        ),
        query(&connection, "SELECT SerialNumber FROM Win32_BaseBoard"),
        query(&connection, "SELECT SerialNumber FROM Win32_BIOS"),
        query(
            &connection,
            "SELECT Name, Manufacturer FROM Win32_Processor"
        ),
    );
    let (system, board, bios, cpu) = (system?, board?, bios?, cpu?);
    let uuid = value(&system, "UUID");
    let cpu_brand = brand(value(&cpu, "Name"))?;
    let os_uuid: String = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            r"SOFTWARE\Microsoft\Cryptography",
            KEY_READ | KEY_WOW64_64KEY,
        )
        .ok()?
        .get_value("MachineGuid")
        .ok()?;
    let os_uuid: String = os_uuid.chars().filter(|c| !c.is_whitespace()).collect();
    digest([
        uuid,
        value(&system, "IdentifyingNumber"),
        clean(value(&board, "SerialNumber")),
        clean(value(&bios, "SerialNumber")),
        &cpu_brand,
        value(&cpu, "Manufacturer"),
        uuid,
        &os_uuid,
    ])
}

#[cfg(target_os = "linux")]
async fn collect() -> Option<String> {
    async fn read(path: &str) -> String {
        tokio::fs::read_to_string(path)
            .await
            .unwrap_or_default()
            .trim()
            .to_owned()
    }
    let (uuid, serial, board, bios, cpu, machine_id) = tokio::join!(
        read("/sys/class/dmi/id/product_uuid"),
        read("/sys/class/dmi/id/product_serial"),
        read("/sys/class/dmi/id/board_serial"),
        read("/sys/class/dmi/id/chassis_serial"),
        read("/proc/cpuinfo"),
        read("/etc/machine-id"),
    );
    let cpu_value = |key: &str| {
        cpu.lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                (name.trim() == key).then(|| value.trim().to_owned())
            })
            .unwrap_or_default()
    };
    let brand = cpu_value("model name");
    let vendor = cpu_value("vendor_id");
    let hardware_uuid = uuid.clone();
    digest([
        &uuid,
        &serial,
        &board,
        &bios,
        &brand,
        &vendor,
        &hardware_uuid,
        &machine_id,
    ])
}

#[cfg(not(any(windows, target_os = "linux")))]
async fn collect() -> Option<String> {
    None
}
