//! 模式：画面与主声音两种资源各归手机还是配件。
//!
//! 初始时各资源的归属写在能力表中。此后配件用 `changeModes` 命令接管或归还一种资源，手机用 `modesChanged`
//! 命令声明各资源当前的归属。车内其他音源需要出声时，配件接管主声音，手机随之停止播放；配件归还主声音，
//! 或用户在手机界面上点击播放、手机收回主声音之后，声音重新归手机。
//!
//! 参照 CastLink 的 `Sources/Protocols/CarPlayReceiverControl/CarPlayModes.swift` 写成，见仓库根目录的
//! `THIRD_PARTY_NOTICES.md`。

use alloc::vec::Vec;

use crate::plist::Value;

const SCREEN: i64 = 1;
const MAIN_AUDIO: i64 = 2;

const TAKE: i64 = 1;
const UNTAKE: i64 = 2;

/// 对方随时可以接管或借用。
const ANYTIME: i64 = 100;
/// 由用户发起；对方收回时同样须由用户发起。
const USER_INITIATED: i64 = 500;

/// 一种资源的归属。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entity {
    Phone,
    Accessory,
}

impl Entity {
    fn number(self) -> i64 {
        match self {
            Entity::Phone => 1,
            Entity::Accessory => 2,
        }
    }

    fn read(value: Option<&Value>) -> Option<Entity> {
        match value?.as_i64()? {
            1 => Some(Entity::Phone),
            2 => Some(Entity::Accessory),
            _ => None,
        }
    }
}

/// 初始模式，写入能力表：配件持有画面，需要声音时同时持有主声音，手机随时可以接管或借用；
/// 各种应用状态均未在进行。
pub fn initial(audio: bool) -> Value {
    let resource = |id: i64| {
        Value::dict([
            ("resourceID", Value::integer(id)),
            ("transferType", Value::integer(TAKE)),
            ("transferPriority", Value::integer(ANYTIME)),
            ("takeConstraint", Value::integer(ANYTIME)),
            ("borrowConstraint", Value::integer(ANYTIME)),
            ("unborrowConstraint", Value::integer(ANYTIME)),
        ])
    };
    let mut resources = Vec::from([resource(SCREEN)]);
    if audio {
        resources.push(resource(MAIN_AUDIO));
    }
    let app_states = [
        Value::dict([
            ("appStateID", Value::integer(2)),
            ("state", Value::Bool(false)),
        ]),
        Value::dict([
            ("appStateID", Value::integer(1)),
            ("speechMode", Value::integer(-1)),
        ]),
        Value::dict([
            ("appStateID", Value::integer(3)),
            ("state", Value::Bool(false)),
        ]),
    ];
    Value::dict([
        ("resources", Value::Array(resources)),
        ("appStates", Value::Array(app_states.into())),
    ])
}

fn change_modes(resource: Value) -> Value {
    Value::dict([
        ("type", Value::string("changeModes")),
        (
            "params",
            Value::dict([("resources", Value::Array([resource].into()))]),
        ),
    ])
}

/// 配件接管主声音的命令。手机收回时须由用户发起；借用（来电、语音助手）随时可以。
pub fn take_main_audio() -> Value {
    change_modes(Value::dict([
        ("resourceID", Value::integer(MAIN_AUDIO)),
        ("transferType", Value::integer(TAKE)),
        ("transferPriority", Value::integer(USER_INITIATED)),
        ("takeConstraint", Value::integer(USER_INITIATED)),
        ("borrowConstraint", Value::integer(ANYTIME)),
    ]))
}

/// 配件归还主声音的命令。
pub fn untake_main_audio() -> Value {
    change_modes(Value::dict([
        ("resourceID", Value::integer(MAIN_AUDIO)),
        ("transferType", Value::integer(UNTAKE)),
    ]))
}

/// 手机声明的主声音归属。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MainAudio {
    /// 当前的持有方；被借用时为借用方。
    pub entity: Option<Entity>,
    /// 长期归属；借用不改变它。
    pub permanent: Option<Entity>,
}

impl MainAudio {
    /// 长期归属；未声明长期归属时取当前的持有方。来电与语音助手只是借用，不视为收回主声音。
    pub fn owner(&self) -> Option<Entity> {
        self.permanent.or(self.entity)
    }
}

/// 从手机发来的一条命令中读取主声音的归属。命令不是 `modesChanged`，或其中没有主声音一项时为 `None`。
pub fn main_audio(command: &Value) -> Option<MainAudio> {
    if command.get("type")?.as_str()? != "modesChanged" {
        return None;
    }
    let resources = command.get("params")?.get("resources")?.as_array()?;
    let resource = resources
        .iter()
        .find(|resource| resource.get("resourceID").and_then(Value::as_i64) == Some(MAIN_AUDIO))?;
    Some(MainAudio {
        entity: Entity::read(resource.get("entity")),
        permanent: Entity::read(resource.get("permanentEntity")),
    })
}

/// 手机声明主声音归属的命令。供仿真与用例使用。
pub fn modes_changed(entity: Entity, permanent: Entity) -> Value {
    let resource = Value::dict([
        ("resourceID", Value::integer(MAIN_AUDIO)),
        ("entity", Value::integer(entity.number())),
        ("permanentEntity", Value::integer(permanent.number())),
    ]);
    Value::dict([
        ("type", Value::string("modesChanged")),
        (
            "params",
            Value::dict([("resources", Value::Array([resource].into()))]),
        ),
    ])
}
