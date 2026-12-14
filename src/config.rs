use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThemeMode {
    /// 樱瞳花嫁痛屏（默认）：圆角霓虹框 + 破框 Q 版角色（温度三态表情）+ CPU 大字/箭头条 + 底部 GPU 独立条
    #[serde(alias = "CyberValkyrie")]
    SakuraBridal,
    /// 赛博樱花双核痛屏：CPU + GPU 双卡片 + 贴边角色 + 内存条
    #[serde(alias = "DualGauge")]
    CyberDualAnime,
    /// 番剧壁纸极简角标：85% 画面完整留给壁纸/GIF/视频，底部手游风状态胶囊
    #[serde(alias = "MinimalOverlay")]
    AnimeWallpaperHud,
    /// 纯背景展示（仅图片/GIF/视频，不叠加文字）
    MediaOnly,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 4] = [
        ThemeMode::SakuraBridal,
        ThemeMode::CyberDualAnime,
        ThemeMode::AnimeWallpaperHud,
        ThemeMode::MediaOnly,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::SakuraBridal => "樱瞳花嫁痛屏 (默认)",
            ThemeMode::CyberDualAnime => "赛博樱花双核痛屏",
            ThemeMode::AnimeWallpaperHud => "番剧壁纸极简角标",
            ThemeMode::MediaOnly => "纯净背景 (无文字)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MascotMode {
    /// 内置原创樱瞳花嫁 Q 版三态表情（<60°C 微笑 / 60-78°C 元气 / >78°C 红温冒汗）
    BuiltinSakura,
    /// 用户自定义透明底 PNG 立绘/贴纸
    CustomImage,
    /// 不显示前景角色
    Hidden,
}

impl MascotMode {
    pub const ALL: [MascotMode; 3] = [
        MascotMode::BuiltinSakura,
        MascotMode::CustomImage,
        MascotMode::Hidden,
    ];

    pub fn label(self) -> &'static str {
        match self {
            MascotMode::BuiltinSakura => "内置樱瞳花嫁 (三态温度联动)",
            MascotMode::CustomImage => "自定义透明 PNG 角色",
            MascotMode::Hidden => "隐藏角色贴纸",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MascotPosition {
    BottomLeft,
    BottomRight,
}

impl MascotPosition {
    pub const ALL: [MascotPosition; 2] = [MascotPosition::BottomLeft, MascotPosition::BottomRight];

    pub fn label(self) -> &'static str {
        match self {
            MascotPosition::BottomLeft => "左侧 C 位",
            MascotPosition::BottomRight => "右侧 C 位",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FillMode {
    /// 等比缩放并裁切填满 480x480
    Cover,
    /// 直接拉伸填满 480x480
    Stretch,
    /// 等比缩放居中留黑边
    Contain,
}

impl FillMode {
    pub const ALL: [FillMode; 3] = [FillMode::Cover, FillMode::Stretch, FillMode::Contain];

    pub fn label(self) -> &'static str {
        match self {
            FillMode::Cover => "裁切填满 (保持比例)",
            FillMode::Stretch => "拉伸填充",
            FillMode::Contain => "居中适应 (留黑边)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Rotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub const ALL: [Rotation; 4] = [
        Rotation::Deg0,
        Rotation::Deg90,
        Rotation::Deg180,
        Rotation::Deg270,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Rotation::Deg0 => "0° (正常)",
            Rotation::Deg90 => "90° (顺时针)",
            Rotation::Deg180 => "180° (装反倒置)",
            Rotation::Deg270 => "270° (逆时针)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub display_enabled: bool,
    pub brightness: u8,
    pub theme: ThemeMode,
    pub background_path: Option<String>,
    pub fill_mode: FillMode,

    // 二次元前景角色贴纸设置
    pub mascot_mode: MascotMode,
    pub custom_mascot_path: Option<String>,
    pub mascot_position: MascotPosition,
    pub mascot_scale: u8, // 60..=140 (%)

    // 物理水冷屏方向校正（仅作用于发送到硬件屏幕的帧，桌面预览窗始终正向）
    pub rotation: Rotation,
    pub flip_h: bool,
    pub flip_v: bool,

    // 视觉微调
    pub overlay_opacity: u8, // 0..=100 仪表盘半透明背景遮罩强度
    pub accent_color: [u8; 3],
    pub secondary_color: [u8; 3],

    // 性能与运行设置
    pub static_fps: u32,
    pub media_fps: u32,
    pub start_minimized: bool,
    pub auto_start: bool,
    pub ffmpeg_path: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            display_enabled: true,
            brightness: 100,
            theme: ThemeMode::SakuraBridal,
            background_path: None,
            fill_mode: FillMode::Cover,
            mascot_mode: MascotMode::BuiltinSakura,
            custom_mascot_path: None,
            mascot_position: MascotPosition::BottomLeft,
            mascot_scale: 100,
            rotation: Rotation::Deg0,
            flip_h: false,
            flip_v: false,
            overlay_opacity: 76,
            accent_color: [255, 134, 190],    // 樱瞳粉
            secondary_color: [120, 224, 255], // 花嫁冰蓝
            static_fps: 1,
            media_fps: 15,
            start_minimized: false,
            auto_start: false,
            ffmpeg_path: "ffmpeg".to_string(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let portable = dir.join("config.toml");
                if portable.exists() {
                    return portable;
                }
            }
        }
        if let Some(proj) = directories::ProjectDirs::from("cc", "ezgame", "valkyrie-480") {
            let dir = proj.config_dir();
            let _ = std::fs::create_dir_all(dir);
            return dir.join("config.toml");
        }
        PathBuf::from("config.toml")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        match std::fs::read_to_string(&path) {
            Ok(content) => toml::from_str(&content).unwrap_or_else(|e| {
                tracing::warn!("解析配置文件失败 ({}): {}, 使用默认配置", path.display(), e);
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)?;
        std::fs::write(&path, content)?;
        Ok(())
    }
}
