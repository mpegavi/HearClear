//! 设置窗口的排版计算。
//!
//! 之前每页的行标签都是手写的 y 坐标，结果标签比旁边的输入框低三四像素，
//! 页面一多就到处错版。这里把「标签和控件垂直居中」变成一条公式：
//! 标签 y = 控件 y + (控件高 − 标签高) / 2，所有页面都从同一处取值。

/// 编辑框、快捷键框、颜色框这类控件的高度。
pub const FIELD_HEIGHT: i32 = 24;
/// 按钮的高度。
pub const BUTTON_HEIGHT: i32 = 26;
/// 标签的高度。
pub const LABEL_HEIGHT: i32 = 22;
/// 下拉框收起时按这个高度画（展开列表另算）。
pub const COMBO_HEIGHT: i32 = 24;

/// 让标签和控件垂直居中：标签 y = 控件 y + (控件高 − 标签高) / 2。
pub fn centered(control_y: i32, control_h: i32, label_h: i32) -> i32 {
    control_y + (control_h - label_h).div_euclid(2)
}

/// 输入框、快捷键框旁边的标签。
pub fn field_label_y(control_y: i32) -> i32 {
    centered(control_y, FIELD_HEIGHT, LABEL_HEIGHT)
}

/// 下拉框旁边的标签。
pub fn combo_label_y(combo_y: i32) -> i32 {
    centered(combo_y, COMBO_HEIGHT, LABEL_HEIGHT)
}

/// 按钮旁边的标签。
pub fn button_label_y(button_y: i32) -> i32 {
    centered(button_y, BUTTON_HEIGHT, LABEL_HEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_sits_in_the_middle_of_its_field() {
        // 24 高的输入框配 22 高的标签：标签往下 1 像素，两边中心重合。
        assert_eq!(field_label_y(100), 101);
        assert_eq!(centered(100, 24, 22) + 11, 100 + 12);
    }

    #[test]
    fn a_combo_label_uses_the_closed_height() {
        assert_eq!(combo_label_y(103), 104);
        assert_eq!(button_label_y(241), 243);
    }

    #[test]
    fn labels_of_any_height_stay_centered() {
        for control_h in [20, 24, 26, 30] {
            for label_h in [16, 20, 22, 24] {
                let label_y = centered(80, control_h, label_h);
                let control_center = 80 + control_h / 2;
                let label_center = label_y + label_h / 2;
                assert!(
                    (label_center - control_center).abs() <= 1,
                    "control_h={control_h} label_h={label_h} label_y={label_y}"
                );
            }
        }
    }
}
