use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profile {
    #[serde(rename = "configVersion")]
    pub config_version: u32,
    pub uuid: String,
    #[serde(rename = "sortIndex")]
    pub sort_index: i32,
    pub servers: Vec<ProfileServerConfig>,
    #[serde(rename = "javaVersion")]
    pub java_version: u32,
    pub version: String,
    #[serde(rename = "clientDir")]
    pub client_dir: String,
    #[serde(rename = "assetIndex")]
    pub asset_index: String,
    pub libraries: Vec<ProfileLibrary>,
    #[serde(rename = "gameJar")]
    pub game_jar: String,
    #[serde(rename = "mainClass")]
    pub main_class: String,
    #[serde(rename = "jvmArgs")]
    pub jvm_args: Vec<String>,
    #[serde(rename = "clientArgs")]
    pub client_args: Vec<String>,
    pub update: Vec<String>,
    #[serde(rename = "updateVerify")]
    pub update_verify: Vec<String>,
    #[serde(rename = "updateExclusions")]
    pub update_exclusions: Vec<String>,
    #[serde(rename = "whiteListType")]
    pub white_list_type: WhiteListType,
    #[serde(rename = "whiteListPermisson")]
    pub white_list_permission: Option<u32>,
    #[serde(rename = "whiteListUUIDs")]
    pub white_list_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileLibrary {
    pub path: String,
    pub sha1: String,
    #[serde(rename = "type")]
    pub kind: LibraryKind,
    pub rules: Option<Vec<LibraryRule>>,
    #[serde(rename = "ignoreClassPath")]
    pub ignore_class_path: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryRule {
    pub action: RuleAction,
    pub os: Option<OperatingSystem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperatingSystem {
    pub name: OsName,
    pub arch: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    Allow,
    Disallow,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OsName {
    Linux,
    Windows,
    #[serde(rename = "osx")]
    Osx,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LibraryKind {
    Library,
    Native,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhiteListType {
    #[serde(rename = "null")]
    None,
    Uuids,
    Permissions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Server {
    Hostname {
        #[serde(rename = "profileUUID")]
        profile_uuid: String,
        title: String,
        hostname: String,
    },
    Address {
        #[serde(rename = "profileUUID")]
        profile_uuid: String,
        title: String,
        ip: String,
        port: u32,
    },
}

impl Server {
    pub fn profile_uuid(&self) -> &str {
        match self {
            Self::Hostname { profile_uuid, .. } | Self::Address { profile_uuid, .. } => {
                profile_uuid
            }
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Hostname { title, .. } | Self::Address { title, .. } => title,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProfileServerConfig {
    Hostname {
        title: String,
        hostname: String,
    },
    Address {
        title: String,
        ip: String,
        port: u32,
    },
}
