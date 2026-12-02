//! Grbl `$N` 固件参数编号到中文名称、单位与说明的映射表（按「名称,单位,说明」格式存储）。

/// `(N, 描述文本)`，按 N 升序排列。
pub const GRBL_SETTING_INFO: &[(i32, &str)] = &[
    (0, "最小步进脉冲长度, 微秒,设置每一步间隔时间，最小3微秒."),
    (1, "步进电机休闲等待时间,毫秒,设置步进电机休闲等待时间，设置成255将禁用步进电机休闲功能。"),
    (2, "反转步进脉冲,掩码,反转步进脉冲，设置轴反转位 (00000ZYX)."),
    (3, "反转步进方向（1反转X、2反转Y、3反转XY、4反转Z、5反转XZ、6反转YZ、7反转XYZ）,掩码,反转步进方向，设置轴方向反转位  (00000ZYX)"),
    (4, "反转步进驱动使能端口信号,布尔,反转步进电机驱动使能端口信号。"),
    (5, "反转限位开关端口信号,布尔,反转所有限位开关端口信号。"),
    (6, "反转对刀端口信号,布尔,反转对刀输入端口信号。"),
    (10, "状态返回设置,掩码,变更状态返回需要包含的数据，关闭某些数据可提高返回速度。"),
    (11, "Junction deviation,millimeters,Sets how fast Grbl travels through consecutive motions. Lower value slows it down."),
    (12, "圆弧精度，你可能永远不需要调整，因为默认值精度已经很高了,毫米"),
    (13, "使用英寸反馈位置,布尔"),
    (20, "启用软限位,布尔,启用软限位来限制机器的行程。"),
    (21, "启用硬件限位,布尔,启用硬件限位来限制机器的行程，当碰到限位开关后机器将停止。"),
    (22, "启用原点寻找，机器将运动到碰到所有限位开关的位置上,布尔,启用寻找原点后，机器将运动到碰到所有限位开关的位置。"),
    (23, "原点方向反转,掩码,原点搜索正向上的方向。 设置轴掩码来改变方向 (00000ZYX)"),
    (24, "原点寻找二次确认速度,毫秒/分钟,当碰到限位开关后，将用一个较慢的速度来移动到一个精确的位置。"),
    (25, "原点寻找速度,毫米/分钟,快速寻找限位开关的速度。"),
    (26, "原点信号去抖动延迟,毫秒,原点触发信号可能会抖动，提高延迟来去除抖动。"),
    (27, "回到机械原点后的停止距离，单位毫米"),
    (30, "最大功率，在舵机写字机模式下为舵机抬笔角度。,RPM、角度,最大功率，设置PWM占空比为100%。在舵机写字机模式下，此值为抬笔后舵机角度。"),
    (31, "最小功率，在舵机写字机模式下为舵机落笔角度。,RPM、角度,最小功率，设置PWM占空比为0%。在舵机写字机模式下，此值为落笔后舵机角度。"),
    (32, "启用激光模式,布尔,Enables laser mode. Consecutive G1/2/3 commands will not halt when spindle speed is changed."),
    (100, "X轴每毫米需要多少步,步/毫米,X轴走一毫米需要多少步。"),
    (101, "Y轴每毫米需要多少步,步/毫米,Y轴走一毫米需要多少步。"),
    (102, "Z轴每毫米需要多少步,步/毫米,Z轴走一毫米需要多少步。"),
    (110, "X轴最大速度,毫米/分钟"),
    (111, "Y轴最大速度,毫米/分钟"),
    (112, "Z轴最大速度,毫米/分钟"),
    (120, "X轴加速度,毫米/每秒的平方,不要太快，否则容易使电机丢步"),
    (121, "Y轴加速度,毫米/每秒的平方,不要太快，否则容易使电机丢步"),
    (122, "Z轴加速度,毫米/每秒的平方,不要太快，否则容易使电机丢步"),
    (130, "X轴最大运行范围,毫米,软限位"),
    (131, "Y轴最大运行范围,毫米,软限位"),
    (132, "Z轴最大运行范围,毫米,软限位"),
];

/// 一个设置项的说明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingInfo {
    pub name: &'static str,
    pub unit: &'static str,
    pub description: &'static str,
}

/// 查 `$N` 的说明：按英文逗号拆成「名称,单位,说明」（说明里可以再有逗号）。没有这一项时返回 `None`
/// 。
pub fn grbl_setting_info(id: i32) -> Option<SettingInfo> {
    let idx = GRBL_SETTING_INFO.binary_search_by_key(&id, |&(n, _)| n).ok()?;
    let mut parts = GRBL_SETTING_INFO[idx].1.splitn(3, ',');
    let name = parts.next().unwrap_or("").trim();
    let unit = parts.next().unwrap_or("").trim();
    let description = parts.next().unwrap_or("").trim();
    Some(SettingInfo { name, unit, description })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_and_split() {
        assert!(GRBL_SETTING_INFO.windows(2).all(|w| w[0].0 < w[1].0));
        let x = grbl_setting_info(110).unwrap();
        assert_eq!(x.name, "X轴最大速度");
        assert_eq!(x.unit, "毫米/分钟");
        assert_eq!(x.description, "");
        let s = grbl_setting_info(30).unwrap();
        assert!(s.name.starts_with("最大功率"));
        assert!(s.description.contains("PWM"));
        assert!(grbl_setting_info(9999).is_none());
    }
}
