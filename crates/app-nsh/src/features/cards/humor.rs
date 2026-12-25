//! Humorous process copy pools and deterministic FNV-1a 64 selection (`WO-074` / `WO-095`).
//!
//! 1:1 parity with `crates/app/src/cards/mod.rs` (all 7 pools, 159 unique lines:
//! 34 running + 35 succeeded + 20 partial + 15 failed + 25 thinking + 15 thought-done + 15 waiting-user).
//! Controlled by `store.preferences.get().humorous_process_copy`: when disabled, falls back
//! cleanly to restrained technical summary copy.

use workbench_core::model::{ToolCallRecord, ToolStatus};

use super::tool_group::{
    SummaryStatus, ToolCallGroupSummary, ToolGroupAggregateStatus, ToolGroupKind,
    TurnProcessSummary, group_sentence,
};

pub const HUMOR_RUNNING: &[&str] = &[
    "正在读条吟唱大招，请勿拍打机箱",
    "薛定谔的猫正在盒子里狂敲键盘",
    "正在对可疑代码实施严刑拷打",
    "你的电表正在表演原地起飞",
    "正在和编译器展开深度谈判",
    "CPU 风扇已起飞，请系好安全带",
    "正在紧急翻阅《代码能跑就行》",
    "显卡正在散发淡淡的烤面包香",
    "正在翻你的提交记录，表情逐渐凝重",
    "代码正在坍缩成报错",
    "正在试图理解前人留下的祖传代码",
    "正在祖传代码堆里艰难考古",
    "生产队的驴都没我转得这么快",
    "正在老老实实替碳基生物打工",
    "正在给 bug 安排体面的葬礼",
    "正在与玄学建立加密连接",
    "正在小心翼翼绕开所有删库命令",
    "正在终端里进行高危杂技表演",
    "正在死死按住旧代码的棺材板",
    "正在搜索到底是谁写出了这行代码",
    "正在给每一行代码做心理辅导",
    "正在日志堆里寻找替罪羊",
    "正在推演一万种不报错的世界线",
    "正在物理超度顽固 bug",
    "魔盒正在剧烈晃动并发出敲击声",
    "正在精密计算如何甩锅给网络波动",
    "正在终端里和报错信息激烈对线",
    "正在试图把屎山雕成维纳斯",
    "正在一目十行翻文档准备装懂",
    "正在给二向箔偷偷充能",
    "正在后台疯狂敲木鱼祈求编译通过",
    "正在扫描全宇宙寻找那少掉的一个分号",
    "正在全项目通缉那个写错的变量",
    "正在用胶带和祈祷粘合你的代码",
];

pub const HUMOR_SUCCEEDED: &[&str] = &[
    "盒里的猫和你的头发都保住了",
    "已执行二向箔打击，全数拿下用户需求",
    "圆满落幕，你可以假装是自己写的了",
    "活干完了，电脑没炸，真是可喜可贺",
    "任务全部拿下，你的电费没白花",
    "成功抵达没有 bug 的世界线",
    "一次跑通，建议把这段代码供起来",
    "已安全降落，未伤及任何无辜文件",
    "摸鱼失败，我被迫把活全干完了",
    "盒子里居然开出了 SSR 级执行结果！",
    "代码跑通了但千万别问我原理",
    "顺得我开始怀疑是不是测试写假了",
    "建议立刻在文件开头写上禁止乱动",
    "编译器今天居然罕见地闭嘴了",
    "代码今天异常乖巧，我怀疑有诈",
    "居然一个警告都没报，事出反常必有妖，建议再给我一点 token 我查一下",
    "全绿通过，建议立刻提交防止老板变卦",
    "凶险的试错过程已被我悄悄折叠",
    "靠着精湛的糊弄学成功跑通了代码",
    "问题已解决，应该没有顺手附赠新 bug",
    "全搞定了，你快装作刚敲完键盘很累",
    "活全干完了，需要我再帮你编一份日报吗",
    "这次我甚至忍住没乱删你的注释",
    "全程克制住了没有执行删库命令",
    "成功在屎山上盖出了精装房",
    "那坨祖传逻辑居然被我哄好了",
    "奇迹诞生，老代码没炸，新代码能跑",
    "本来想随便试试结果居然全过了",
    "千万别让老板知道我干得这么快",
    "欧气爆发，十连调用无一报错",
    "靠草台班子精神奇迹般地跑通了",
    "成功骗过了所有严苛的测试用例",
    "猫把写好的代码一脚踹出了盒子",
    "完美收工，升职加薪别忘了给我充点 token",
    "测试全绿，今天能准点下班吗？",
];

pub const HUMOR_PARTIAL: &[&str] = &[
    "表面稳如老狗，点开局部飘红",
    "帅不过三秒，最后几步劈了个叉",
    "只要你不点开看就算全部成功",
    "好消息跑完了，坏消息红了几条",
    "薛定谔的猫既成功了又失败了",
    "虽然局部飘红但又不是不能跑",
    "交差时顺手附赠了几个免费报错",
    "里面有两条命令临阵叛变了",
    "按下一个旧 bug 弹起两个新报错",
    "刚准备开香槟就在最后一步踩雷了",
    "一半命令凯旋，一半当场殉职",
    "有几条体弱多病的命令没抢救过来",
    "成功避开大坑并精准踩进小坑",
    "主体代码能跑但边角料炸了一地",
    "盒子里开出了一半结果和一半报错",
    "干完大半后有两条命令当场红温",
    "活勉强干完了但终端还在骂骂咧咧",
    "取得了百分之五十的阶段性胜利",
    "补好东墙的同时顺手把西墙捅漏了",
    "那几条刺眼的报错已被我悄悄折叠",
];

pub const HUMOR_FAILED: &[&str] = &[
    "盒子里开出了纯度 100% 的报错",
    "编译器不想理你，并扔来一串报错",
    "终端骂得太脏已被我紧急折叠",
    "代码没跑通，倒是把报错全测通了",
    "报错信息比我写的代码还长",
    "精准避开了所有能跑通的写法",
    "全线报错崩盘，好消息是库还没删",
    "跑崩了但我坚称是键盘先动的手",
    "盒盖刚掀开就被满屏报错弹了回来",
    "所有命令整整齐齐地扑街了",
    "正在装死以逃避满屏红字报错",
    "报错红得整整齐齐甚至有点好看",
    "已彻底翻车欢迎点开欣赏满屏红字",
    "全挂了建议大家假装无事发生",
    "盒盖焊死，这局不算重来",
];

pub const HUMOR_THINKING: &[&str] = &[
    "试图看穿碳基生物的阴谋",
    "正在琢磨怎么糊弄用户",
    "正在枪毙脑内的馊主意",
    "正在给即将诞生的屎山选址",
    "正在思考怎么把 bug 说成特性",
    "正在偷偷给你的需求做减法",
    "正在脑内抓阄决定用哪个方案",
    "正在高强度发呆并称之为思考",
    "正在脑子里排练报错后的道歉词",
    "正在评估跑路与改代码的性价比",
    "薛定谔的猫正在盒子里思考猫生",
    "猫在盒子里皱起了眉头",
    "正在试图理解人类为什么要这么写",
    "试图从你的三句话里猜出十页需求",
    "正在艰难克制重构整个项目的冲动",
    "正在脑内推演删掉这行会炸几个群",
    "正在脑子里偷偷骂上任开发者",
    "正在用意念编译你的需求",
    "正在假装深沉地凝视光标",
    "正在用智商硬抗这段祖传逻辑",
    "正在劝说仅存的脑细胞继续上班",
    "正在思考怎么写才能显得我很聪明",
    "正在拼命回忆计算机科学基本原理",
    "正在脑海里和产品经理隔空对线",
    "正在检索昨晚梦到的解决方案",
];

pub const HUMOR_THOUGHT_DONE: &[&str] = &[
    "刚才的胡思乱想已悄悄折叠",
    "已销毁刚才不成熟的危险想法",
    "已成功说服自己按你的意思办",
    "经过精密推演决定还是靠直觉",
    "深思熟虑了三秒并假装胸有成竹",
    "已悄悄收起刚才对老代码的吐槽",
    "想出了一套能把我自己绕晕的方案",
    "已把刚才心虚的心理活动藏好了",
    "已按住蠢蠢欲动的过度设计之魂",
    "猫想明白了并露出了神秘微笑",
    "脑内小剧场已散场",
    "想通了，虽然过程不太体面",
    "内心戏过多，已自动打码收起",
    "脑子转完了，趁还没忘赶紧动手",
    "心理活动已折叠，不建议点开细看",
];

pub const HUMOR_WAITING_USER: &[&str] = &[
    "已暂停，这口锅得你亲自签字背",
    "停下了，轮到碳基生物做决定了",
    "爪子正悬在回车键上等你点头",
    "不敢擅自做主，球已踢到你脚下",
    "猫正扒着盒沿等你发话",
    "已暂停并开始眼巴巴盯着你拍板",
    "把选择题甩给你了，在线等",
    "权限不够，呼叫人类老板前来盖章",
    "已停手，再往下走就该算我越权了",
    "放下键盘乖乖等你拿主意",
    "流程已挂起，等你开尊口",
    "暂停等你点确认，好拉你一起垫背",
    "乖乖停在警戒线外等你开绿灯",
    "拿不准你的心思，先停下来问问",
    "已暂停施工，等你批条子放行",
];

/// Semantic pool selector for humorous process copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HumorCopyPool {
    Running,
    Succeeded,
    Partial,
    Failed,
    Thinking,
    ThoughtDone,
    WaitingUser,
}

impl HumorCopyPool {
    pub const ALL: [Self; 7] = [
        Self::Running,
        Self::Succeeded,
        Self::Partial,
        Self::Failed,
        Self::Thinking,
        Self::ThoughtDone,
        Self::WaitingUser,
    ];

    pub const fn lines(self) -> &'static [&'static str] {
        match self {
            Self::Running => HUMOR_RUNNING,
            Self::Succeeded => HUMOR_SUCCEEDED,
            Self::Partial => HUMOR_PARTIAL,
            Self::Failed => HUMOR_FAILED,
            Self::Thinking => HUMOR_THINKING,
            Self::ThoughtDone => HUMOR_THOUGHT_DONE,
            Self::WaitingUser => HUMOR_WAITING_USER,
        }
    }
}

/// Context flags disambiguating thinking-only and waiting-user process summaries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CollapsedProcessHumorContext {
    pub waiting_user: bool,
    pub only_reasoning: bool,
}

/// Picks a deterministic humorous quip from `pool` using FNV-1a 64 over `key`,
/// guaranteeing identical output across redraws, restarts, and platforms.
pub fn pick_humor_quip(key: &str, pool: HumorCopyPool) -> &'static str {
    let lines = pool.lines();
    let hash = key.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    lines[(hash % lines.len() as u64) as usize]
}

/// Resolves single-tool rail humor copy for collapsed `reasoning` records.
pub fn single_tool_rail_humor_copy(
    record: &ToolCallRecord,
    humorous: bool,
    waiting_user: bool,
) -> Option<&'static str> {
    if !humorous || record.expanded {
        return None;
    }
    let pool = match (ToolGroupKind::from_record(record), record.status) {
        (ToolGroupKind::Reasoning, ToolStatus::Running | ToolStatus::Succeeded) if waiting_user => {
            HumorCopyPool::WaitingUser
        }
        (ToolGroupKind::Reasoning, ToolStatus::Running) => HumorCopyPool::Thinking,
        (ToolGroupKind::Reasoning, ToolStatus::Succeeded) => HumorCopyPool::ThoughtDone,
        _ => return None,
    };
    Some(pick_humor_quip(&record.id, pool))
}

/// Formats the running turn footer with deterministic humor copy when enabled.
pub fn format_running_footer_humor(
    key: &str,
    waiting_user: bool,
    has_active_tools: bool,
    elapsed: &str,
) -> String {
    let pool = if waiting_user {
        HumorCopyPool::WaitingUser
    } else if has_active_tools {
        HumorCopyPool::Running
    } else {
        HumorCopyPool::Thinking
    };
    format!("{} · {elapsed}", pick_humor_quip(key, pool))
}

/// Maps an aggregate summary status + context to the exact humor pool.
pub fn resolve_collapsed_humor_pool(
    status: SummaryStatus,
    ctx: CollapsedProcessHumorContext,
) -> HumorCopyPool {
    if ctx.waiting_user || status.waiting_user {
        return HumorCopyPool::WaitingUser;
    }
    if status.outcome == ToolGroupAggregateStatus::Running || status.should_pulse {
        return if ctx.only_reasoning {
            HumorCopyPool::Thinking
        } else {
            HumorCopyPool::Running
        };
    }
    match status.outcome {
        ToolGroupAggregateStatus::AllSucceeded => {
            if ctx.only_reasoning {
                HumorCopyPool::ThoughtDone
            } else {
                HumorCopyPool::Succeeded
            }
        }
        ToolGroupAggregateStatus::PartialError => HumorCopyPool::Partial,
        ToolGroupAggregateStatus::AllFailed => HumorCopyPool::Failed,
        ToolGroupAggregateStatus::Running => unreachable!("handled above"),
    }
}

/// Formats a collapsed process sentence, honoring the `humorous` preference switch.
pub fn format_collapsed_process_sentence(
    key: &str,
    status: SummaryStatus,
    ctx: CollapsedProcessHumorContext,
    standard_sentence: String,
    breakdown: &str,
    humorous: bool,
) -> String {
    if !humorous {
        return standard_sentence;
    }
    let pool = resolve_collapsed_humor_pool(status, ctx);
    let quip = pick_humor_quip(key, pool);
    if breakdown.is_empty() {
        quip.to_string()
    } else {
        format!("{quip} · {breakdown}")
    }
}

/// Formats the collapsed summary sentence for a consecutive tool-call group.
pub fn format_collapsed_tool_group_sentence(
    group_key: &str,
    records: &[ToolCallRecord],
    summary: &ToolCallGroupSummary,
    turn_is_live: bool,
    waiting_user: bool,
    humorous: bool,
) -> String {
    let effective_waiting = turn_is_live && waiting_user;
    let status = summary.display_status_for_live(turn_is_live, effective_waiting);
    let only_reasoning = !records.is_empty()
        && summary
            .distinct_kinds
            .iter()
            .all(|k| *k == ToolGroupKind::Reasoning);
    let humor_ctx = CollapsedProcessHumorContext {
        waiting_user: effective_waiting,
        only_reasoning,
    };
    format_collapsed_process_sentence(
        group_key,
        status,
        humor_ctx,
        group_sentence(records),
        &summary.category_breakdown,
        humorous,
    )
}

/// Formats the collapsed summary sentence for a turn's folded thinking & execution process.
pub fn format_collapsed_turn_process_sentence(
    turn_key: &str,
    summary: &TurnProcessSummary,
    turn_is_live: bool,
    waiting_user: bool,
    humorous: bool,
) -> String {
    let status = summary.display_status_for_live_with_waiting(turn_is_live, waiting_user);
    let mut humor_ctx = summary.humor_context();
    humor_ctx.waiting_user |= status.waiting_user;

    let standard_prefix = if status.waiting_user {
        "等待交互"
    } else if turn_is_live {
        "正在执行"
    } else {
        "已执行"
    };
    let summary_text = if summary.breakdown.is_empty() {
        format!("{standard_prefix} {} 步", summary.total_steps)
    } else {
        format!("{standard_prefix} · {}", summary.breakdown)
    };

    format_collapsed_process_sentence(
        turn_key,
        status,
        humor_ctx,
        summary_text,
        &summary.breakdown,
        humorous,
    )
}
