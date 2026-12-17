//! 亿连的业务命令号，以及回执规则特殊的几条命令。
//!
//! 说明中描述的车机行为只对照一个版本的车机应用核对过，其他车机、其他版本可能不同。
//!
//! 参照 CastLink 的 `Sources/Protocols/EasyConnProtocol/EasyConnCommand.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

/// 车机发给手机的命令（`0x0001xxxx`）中规则特殊的几条。
pub mod c2p {
    /// 车机对各条音轨的声音经何处传输提出要求，见 [`crate::audio::Routing`]。不应答时车机的声音初始化会一直重试。
    pub const AUDIO_CONFIG: u32 = 0x0001_0020;
    pub const CAR_RECORD_DATA: u32 = 0x0001_0060;
    /// 车机的界面切换为夜间或日间的样式，见 [`crate::status::night`]。
    pub const NIGHT_MODE: u32 = 0x0001_0200;
    pub const VEHICLE_INFO: u32 = 0x0001_02B0;
    pub const CHECK_OTA_UPDATE_STATUS: u32 = 0x0001_0310;
    pub const GET_OTA_UPDATE_DATA: u32 = 0x0001_0320;
    pub const GET_BULK_DATA: u32 = 0x0001_0330;
    pub const CHECK_CAR_UUID: u32 = 0x0001_03B0;
    pub const CHECK_SN: u32 = 0x0001_03E0;
    /// 车机询问手机的位置。未得到位置时车机间隔两秒再问，共三次。
    pub const LOCATION_QUERY: u32 = 0x0001_0430;
    /// 车机状态通知，见 [`crate::status`]。
    pub const CAR_STATUS: u32 = 0x0001_0460;
    pub const AUDIO_PLAY_END: u32 = 0x0001_0480;
    /// 车机的自定义数据。车机发送之后等待应答，正文为何均须应答。
    pub const CUSTOM_DATA: u32 = 0x0001_0600;
    pub const SET_PHONE_FTP_BANDWIDTH: u32 = 0x0001_0690;
    /// 车机要求手机停止投屏：使用者在车机上退出了投屏，或车机改用其他连接。没有正文。
    pub const REQUEST_APP_STOP: u32 = 0x0001_06F0;
    /// 车机询问手机上的应用能否联网，每两秒一次。
    pub const NETWORKING_CHECK: u32 = 0x0001_0750;
    pub const REMOTE_LOG_REPORT: u32 = 0x0001_0780;

    /// 车机发送之后**不读取应答**的单向命令：手机不得回复任何字节，否则多出的一包会被车机当作下一个请求的应答读取，
    /// 此后每个应答都错开一个。
    pub const ONE_WAY: [u32; 4] = [
        VEHICLE_INFO,
        CHECK_OTA_UPDATE_STATUS,
        GET_OTA_UPDATE_DATA,
        GET_BULK_DATA,
    ];

    /// 车机经手机的网络进行授权校验的两条命令：一律应答「不支持」（[`super::sys::UNSUPPORT`]），不为车机伪造授权结果。
    pub const LICENSE_CHECKS: [u32; 2] = [CHECK_CAR_UUID, CHECK_SN];

    /// 内容不解析也不保存，只以正文为空的「命令号加一」应答的命令。
    pub const ACKNOWLEDGED_UNREAD: [u32; 4] = [
        SET_PHONE_FTP_BANDWIDTH,
        REMOTE_LOG_REPORT,
        AUDIO_PLAY_END,
        CUSTOM_DATA,
    ];

    /// 以固定的正文应答（命令号加一）的两条询问：转接盒不提供位置，也不代车机联网。
    ///
    /// 位置的应答须同时含有 `status`、`longitude`、`latitude` 三项，经纬度须写成带小数点的数；
    /// 能否联网的应答中 `status` 是整数。不按格式应答时，车机每次询问都记录一条错误。
    pub const ANSWERED: [(u32, &[u8]); 2] = [
        (
            LOCATION_QUERY,
            br#"{"status":false,"longitude":0.0,"latitude":0.0}"#,
        ),
        (NETWORKING_CHECK, br#"{"status":0}"#),
    ];

    /// 车机麦克风的数据（`0x10060`）每包均须回执（命令号加一）。
    pub const AUDIO_DATA_REPLY: u32 = 0x0001_0061;

    pub fn is_one_way(command: u32) -> bool {
        ONE_WAY.contains(&command)
    }

    pub fn is_license_check(command: u32) -> bool {
        LICENSE_CHECKS.contains(&command)
    }

    pub fn is_acknowledged_unread(command: u32) -> bool {
        ACKNOWLEDGED_UNREAD.contains(&command)
    }

    /// 该询问的固定应答的正文。不是 [`ANSWERED`] 中的询问时为 `None`。
    pub fn answer(command: u32) -> Option<&'static [u8]> {
        ANSWERED
            .into_iter()
            .find_map(|(asked, body)| (asked == command).then_some(body))
    }
}

/// 手机发给车机的请求命令号（`0x0002xxxx`）。
///
/// 请求号均为偶数：车机只按偶数号分发，处理之后以「请求号加一」的奇数号作为回执；向车机发送奇数号时，
/// 车机判为不支持并应答 [`sys::UNSUPPORT`]。整张表列于 [`p2c::REQUESTS`]。
pub mod p2c {
    pub const REMOTE_AUTH_RESULT: u32 = 0x0002_0010;
    pub const APP_STATUS_FOREGROUND: u32 = 0x0002_0020;
    pub const APP_STATUS_BACKGROUND: u32 = 0x0002_0030;
    pub const APP_STATUS_SCREEN_LOCKED: u32 = 0x0002_0040;
    pub const APP_STATUS_SCREEN_UNLOCKED: u32 = 0x0002_0050;
    pub const APP_HORIZONTAL_UNSUPPORTED: u32 = 0x0002_0060;
    pub const APP_HORIZONTAL_SUPPORT: u32 = 0x0002_0070;
    pub const CALL_OUT_BY_BLUETOOTH: u32 = 0x0002_0080;
    pub const AUDIO_START: u32 = 0x0002_0090;
    pub const AUDIO_VOLUME: u32 = 0x0002_00A0;
    pub const AUDIO_STOP: u32 = 0x0002_00D0;
    pub const AUDIO_INTERRUPT: u32 = 0x0002_00E0;
    pub const CAR_RECORD_START: u32 = 0x0002_00F0;
    pub const CAR_RECORD_STOP: u32 = 0x0002_0100;
    pub const APP_HUD: u32 = 0x0002_0110;
    pub const BULK_DATA: u32 = 0x0002_0140;
    pub const STOP_SERVICE: u32 = 0x0002_0150;
    pub const APP_JSON_DATA: u32 = 0x0002_0160;
    pub const SWITCH_TO_SYSTEM_MAIN_PAGE: u32 = 0x0002_0170;
    pub const CHECK_CAR_UUID_RESULT: u32 = 0x0002_0180;
    pub const DOWNLOAD_CAR_UUID_LICENSE_RESULT: u32 = 0x0002_0190;
    pub const REGISTER_CAR_UUID_RESULT: u32 = 0x0002_01A0;
    pub const FTP_SERVER_OPENED: u32 = 0x0002_01B0;
    pub const CHECK_SN_RESULT: u32 = 0x0002_01C0;
    pub const SWITCH_TO_FRONT: u32 = 0x0002_01D0;
    pub const NAVI_STATUS: u32 = 0x0002_01E0;
    pub const VR_STATUS: u32 = 0x0002_01F0;
    pub const MUSIC_STATUS: u32 = 0x0002_0200;
    pub const ACQUIRE_BLUETOOTH: u32 = 0x0002_0210;
    pub const CAR_CMD: u32 = 0x0002_0230;
    pub const OPEN_BLUETOOTH: u32 = 0x0002_0250;
    pub const LAUNCH_PHONE_APP: u32 = 0x0002_0260;
    pub const PHONE_APP_QUIT: u32 = 0x0002_0270;
    pub const OTA_FTP_SERVER_OPENED: u32 = 0x0002_0280;
    pub const OTA_RESULT: u32 = 0x0002_0290;
    pub const BLUETOOTH_SETTING: u32 = 0x0002_02A0;
    pub const MUSIC_INFO: u32 = 0x0002_02B0;
    pub const INPUT_START: u32 = 0x0002_02C0;
    pub const INPUT_CANCEL: u32 = 0x0002_02D0;
    pub const VR_TEXT: u32 = 0x0002_02E0;
    pub const CUSTOM_DATA: u32 = 0x0002_02F0;
    pub const INPUT_TEXT: u32 = 0x0002_0300;
    pub const TALKIE_STATUS: u32 = 0x0002_0310;
    pub const PAGE_LIST_RESULT: u32 = 0x0002_0320;
    pub const PAGE_ICON_RESULT: u32 = 0x0002_0330;
    pub const WEATHER_RESULT: u32 = 0x0002_0340;
    pub const VR_TIPS_RESULT: u32 = 0x0002_0350;
    pub const OTA_DOWNLOAD_FROM_PHONE: u32 = 0x0002_0360;
    pub const SWITCH_EASYCONN_TO_BACKGROUND: u32 = 0x0002_0370;
    pub const HU_BT_NOT_MATCH: u32 = 0x0002_0380;
    pub const ENABLE_OR_DISABLE_UPLOAD_GPS_INFO: u32 = 0x0002_0390;
    pub const ENABLE_OR_DISABLE_AOA_HID: u32 = 0x0002_03A0;
    pub const DLNA_ACTION: u32 = 0x0002_03B0;
    pub const PHONE_CONTROL_CAR: u32 = 0x0002_03C0;
    pub const SPEECH_ACTION: u32 = 0x0002_03D0;
    pub const APP_HUD_ROAD_JUNCTION_PICTURE: u32 = 0x0002_03E0;
    pub const PAGE_INSTALL_RESULT: u32 = 0x0002_03F0;
    pub const APP_PAGE_STATUS: u32 = 0x0002_0400;
    pub const APP_ADB_SHELL_CMD: u32 = 0x0002_0410;
    pub const MOBILE_PHONE_NOTIFICATION: u32 = 0x0002_0420;
    pub const NOTIFY_FUNCTION_STATE: u32 = 0x0002_0430;
    pub const APP_HUD_LANE_GUIDANCE_PICTURE: u32 = 0x0002_0440;
    pub const NOTIFY_MUSIC_INFO_COVER: u32 = 0x0002_0450;
    pub const NOTIFY_PARALLEL_WORLD_CACHE: u32 = 0x0002_0460;
    pub const NOTIFY_PARALLEL_WORLD_AUDIO_SOURCE: u32 = 0x0002_0470;
    pub const TALK_TEAM_UP_STATUS: u32 = 0x0002_0490;
    pub const VIRTUAL_INST_STATE_CHANGED: u32 = 0x0002_04B0;
    pub const HARDWARE_PERMISSION_STATE_CHANGED: u32 = 0x0002_04C0;

    /// 车机可识别的全部请求号。此外的命令号（包括各请求的回执号），车机一律应答 [`super::sys::UNSUPPORT`]。
    pub const REQUESTS: [u32; 68] = [
        REMOTE_AUTH_RESULT,
        APP_STATUS_FOREGROUND,
        APP_STATUS_BACKGROUND,
        APP_STATUS_SCREEN_LOCKED,
        APP_STATUS_SCREEN_UNLOCKED,
        APP_HORIZONTAL_UNSUPPORTED,
        APP_HORIZONTAL_SUPPORT,
        CALL_OUT_BY_BLUETOOTH,
        AUDIO_START,
        AUDIO_VOLUME,
        AUDIO_STOP,
        AUDIO_INTERRUPT,
        CAR_RECORD_START,
        CAR_RECORD_STOP,
        APP_HUD,
        BULK_DATA,
        STOP_SERVICE,
        APP_JSON_DATA,
        SWITCH_TO_SYSTEM_MAIN_PAGE,
        CHECK_CAR_UUID_RESULT,
        DOWNLOAD_CAR_UUID_LICENSE_RESULT,
        REGISTER_CAR_UUID_RESULT,
        FTP_SERVER_OPENED,
        CHECK_SN_RESULT,
        SWITCH_TO_FRONT,
        NAVI_STATUS,
        VR_STATUS,
        MUSIC_STATUS,
        ACQUIRE_BLUETOOTH,
        CAR_CMD,
        OPEN_BLUETOOTH,
        LAUNCH_PHONE_APP,
        PHONE_APP_QUIT,
        OTA_FTP_SERVER_OPENED,
        OTA_RESULT,
        BLUETOOTH_SETTING,
        MUSIC_INFO,
        INPUT_START,
        INPUT_CANCEL,
        VR_TEXT,
        CUSTOM_DATA,
        INPUT_TEXT,
        TALKIE_STATUS,
        PAGE_LIST_RESULT,
        PAGE_ICON_RESULT,
        WEATHER_RESULT,
        VR_TIPS_RESULT,
        OTA_DOWNLOAD_FROM_PHONE,
        SWITCH_EASYCONN_TO_BACKGROUND,
        HU_BT_NOT_MATCH,
        ENABLE_OR_DISABLE_UPLOAD_GPS_INFO,
        ENABLE_OR_DISABLE_AOA_HID,
        DLNA_ACTION,
        PHONE_CONTROL_CAR,
        SPEECH_ACTION,
        APP_HUD_ROAD_JUNCTION_PICTURE,
        PAGE_INSTALL_RESULT,
        APP_PAGE_STATUS,
        APP_ADB_SHELL_CMD,
        MOBILE_PHONE_NOTIFICATION,
        NOTIFY_FUNCTION_STATE,
        APP_HUD_LANE_GUIDANCE_PICTURE,
        NOTIFY_MUSIC_INFO_COVER,
        NOTIFY_PARALLEL_WORLD_CACHE,
        NOTIFY_PARALLEL_WORLD_AUDIO_SOURCE,
        TALK_TEAM_UP_STATUS,
        VIRTUAL_INST_STATE_CHANGED,
        HARDWARE_PERMISSION_STATE_CHANGED,
    ];

    pub fn is_request(command: u32) -> bool {
        REQUESTS.contains(&command)
    }
}

/// 系统与错误命令（`0x7000xxxx` / `0x8000xxxx`）。
pub mod sys {
    pub const HEART_BEAT: u32 = 0x7000_0001;
    /// 手机在车机的邀请端口上邀请它反向连接。
    pub const INVITE: u32 = 0x7000_0010;
    /// 车机对邀请的应答。
    pub const INVITE_ACK: u32 = 0x7000_0011;
    pub const AUTH_REQ_CLIENT_INFO: u32 = 0x7000_0020;
    pub const INPUT_SELECTION: u32 = 0x7000_0030;
    pub const UNSUPPORT: u32 = 0x8000_0010;
    /// AOA-HID 触控注入命令号（USB HID 报告路径）。
    pub const APP_TOUCH_EVENT_SDK: u32 = 0x6000_0050;
}

/// 控制端口上的命令。
pub mod control {
    /// 「不支持的命令」，正文为空。对未知的控制命令都须回复该包，不回复时车机会在控制端口上等待约十秒后超时断开。
    pub const UNSUPPORTED: u32 = 0x7F02;
}
