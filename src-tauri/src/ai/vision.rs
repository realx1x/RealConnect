use super::Result;
use png::{BitDepth, ColorType, Decoder, Encoder, Transformations};
use quick_xml::{events::Event, Reader, XmlVersion};
use std::io::Cursor;

const XML: &str = "无法安全读取当前控件，请手动查看手机页面";
const IMAGE: &str = "无法可靠裁剪当前画面，未发送图片";

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Area {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Area {
    fn parse(value: &str) -> Option<Self> {
        let (a, b) = value
            .strip_prefix('[')?
            .strip_suffix(']')?
            .split_once("][")?;
        let (x, y) = a.split_once(',')?;
        let (u, v) = b.split_once(',')?;
        let area = Self {
            left: x.parse().ok()?,
            top: y.parse().ok()?,
            right: u.parse().ok()?,
            bottom: v.parse().ok()?,
        };
        (area.left < area.right
            && area.top < area.bottom
            && area.right <= 8192
            && area.bottom <= 8192)
            .then_some(area)
    }
    pub fn center(self) -> (u32, u32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }
    fn height(self) -> u32 {
        self.bottom - self.top
    }
    fn width(self) -> u32 {
        self.right - self.left
    }
    fn contains(self, other: Self) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }
    fn overlaps(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }
    fn swipe(self) -> (u32, u32, u32) {
        (
            self.center().0,
            self.top + self.height() * 3 / 4,
            self.top + self.height() / 4,
        )
    }
}

#[derive(Debug, Default, PartialEq)]
struct Node {
    label: String,
    id: String,
    class: String,
    area: Option<Area>,
    checked: Option<bool>,
    selected: bool,
    clickable: bool,
    enabled: bool,
    scrollable: bool,
    opaque: bool,
    parent: Option<usize>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    root: Area,
    rotation: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct MenuItem {
    pub label: String,
    pub area: Area,
}

#[derive(Clone, Copy)]
pub(super) struct Control {
    pub value: bool,
    pub clickable: bool,
    pub area: Area,
}

fn switch(node: &Node) -> bool {
    node.class.ends_with("Switch")
        || node.class.ends_with("SwitchCompat")
        || node.id.ends_with("/switch_widget")
        || node.id.ends_with("/switch_bar_switch")
}

fn adjustable(node: &Node) -> bool {
    node.checked.is_some()
        || switch(node)
        || [
            "SeekBar",
            "RatingBar",
            "Slider",
            "NumberPicker",
            "Spinner",
            "ToggleButton",
        ]
        .iter()
        .any(|suffix| node.class.ends_with(suffix))
}

fn dark_text(text: &str) -> bool {
    matches!(
        text.to_ascii_lowercase().as_str(),
        "深色模式" | "深色主题" | "暗色模式" | "深色" | "夜间模式" | "dark mode" | "dark theme"
    )
}

fn notification_text(text: &str, name: &str) -> bool {
    let s = text.to_lowercase();
    matches!(
        s.as_str(),
        "允许通知"
            | "显示通知"
            | "所有通知"
            | "允许发送通知"
            | "allow notifications"
            | "show notifications"
            | "all notifications"
    ) || ["所有通知", "的所有通知"]
        .iter()
        .any(|suffix| text == format!("{name}{suffix}") || text == format!("{name} {suffix}"))
        || s == format!("all {} notifications", name.to_lowercase())
}

fn sensitive_panel(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "验证码",
        "输入密码",
        "支付密码",
        "确认支付",
        "立即支付",
        "付款码",
        "收款码",
        "登录验证",
        "身份验证",
        "安全验证",
        "解锁图案",
        "银行卡号",
        "助记词",
        "私钥",
        "password",
        "passcode",
        "verification code",
        "one-time code",
        "pinentry",
        "pay_confirm",
        "card_number",
        "credit_card",
        "biometric",
        "recovery phrase",
    ]
    .iter()
    .any(|word| text.contains(word))
}

// 只将明确的导航词作为候选。列表正文、昵称和自由文本不参与模型选点。
fn menu_label(label: &str) -> bool {
    matches!(
        label.to_ascii_lowercase().as_str(),
        "首页"
            | "主页"
            | "我的"
            | "我"
            | "个人中心"
            | "发现"
            | "通讯录"
            | "微信"
            | "消息"
            | "动态"
            | "推荐"
            | "关注页"
            | "分类"
            | "视频"
            | "音乐"
            | "播客"
            | "收藏"
            | "我的收藏"
            | "历史记录"
            | "浏览历史"
            | "足迹"
            | "相册"
            | "照片"
            | "最近"
            | "文件"
            | "本地"
            | "下载管理"
            | "工具"
            | "更多"
            | "菜单"
            | "更多选项"
            | "设置"
            | "应用设置"
            | "系统设置"
            | "通用"
            | "通用设置"
            | "外观"
            | "主题"
            | "显示"
            | "显示和亮度"
            | "显示与亮度"
            | "显示设置"
            | "字体大小"
            | "字体与显示大小"
            | "屏幕刷新率"
            | "刷新率"
            | "屏幕分辨率"
            | "通知"
            | "通知管理"
            | "新消息通知"
            | "消息通知"
            | "声音和振动"
            | "声音与振动"
            | "存储"
            | "存储空间"
            | "电池"
            | "关于"
            | "关于手机"
            | "关于本机"
            | "关于微信"
            | "帮助"
            | "帮助与反馈"
            | "搜索"
            | "搜索结果"
            | "home"
            | "me"
            | "profile"
            | "discover"
            | "contacts"
            | "chats"
            | "messages"
            | "library"
            | "favorites"
            | "history"
            | "albums"
            | "photos"
            | "files"
            | "more"
            | "more options"
            | "menu"
            | "settings"
            | "general"
            | "appearance"
            | "display"
            | "font size"
            | "notifications"
            | "storage"
            | "battery"
            | "about"
            | "about phone"
            | "help"
            | "search"
    )
}

pub(super) fn navigation_label(label: &str) -> bool {
    // “收藏”也可能是直接改变状态的按钮，只识别，不点击。
    label != "收藏" && menu_label(label)
}

impl Tree {
    pub fn parse(raw: &str) -> Result<Self> {
        Self::parse_for(raw, "com.android.settings", true)
    }

    pub fn page(raw: &str, package: &str) -> Result<Self> {
        Self::parse_for(raw, package, false)
    }

    fn parse_for(raw: &str, package: &str, settings_action: bool) -> Result<Self> {
        let start = raw.find("<hierarchy").ok_or(XML)?;
        let end = raw.rfind("</hierarchy>").ok_or(XML)? + "</hierarchy>".len();
        let mut reader = Reader::from_str(raw.get(start..end).ok_or(XML)?);
        reader.config_mut().expand_empty_elements = true;
        let mut nodes: Vec<Node> = Vec::new();
        let mut stack = Vec::new();
        let mut rotation = None;
        let mut closed = false;
        loop {
            match reader.read_event().map_err(|_| XML)? {
                Event::Start(el) if el.name().as_ref() == "hierarchy" && rotation.is_none() => {
                    let attr = el
                        .try_get_attribute("rotation")
                        .map_err(|_| XML)?
                        .ok_or(XML)?;
                    rotation = Some(match attr.value.as_ref() {
                        "0" => 0,
                        "1" => 1,
                        "2" => 2,
                        "3" => 3,
                        _ => return Err(XML.into()),
                    });
                }
                Event::Start(el)
                    if el.name().as_ref() == "node" && rotation.is_some() && !closed =>
                {
                    if nodes.len() >= 1800
                        || stack.len() >= 80
                        || (!nodes.is_empty() && stack.is_empty())
                    {
                        return Err(XML.into());
                    }
                    let mut n = Node {
                        parent: stack.last().copied(),
                        ..Default::default()
                    };
                    let mut checkable = false;
                    let mut editable = false;
                    let mut desc = String::new();
                    let mut own = false;
                    for attr in el.attributes() {
                        let attr = attr.map_err(|_| XML)?;
                        if attr.value.len() > 8192 {
                            return Err(XML.into());
                        }
                        let value = attr
                            .normalized_value(XmlVersion::Implicit1_0)
                            .map_err(|_| XML)?;
                        match attr.key.as_ref() {
                            "package" => {
                                own = value == package
                                    || (value == "android"
                                        && (settings_action || !stack.is_empty()))
                            }
                            "text" => n.label = value.trim().to_owned(),
                            "content-desc" => desc = value.trim().to_owned(),
                            "resource-id" => n.id = value.into_owned(),
                            "class" => n.class = value.into_owned(),
                            "bounds" => n.area = Area::parse(&value),
                            "enabled" => n.enabled = value == "true",
                            "clickable" => n.clickable = value == "true",
                            "selected" => n.selected = value == "true",
                            "editable" => editable = value == "true",
                            "scrollable" => n.scrollable = value == "true",
                            "checkable" => checkable = value == "true",
                            "checked" => n.checked = value.parse().ok(),
                            "password" if value == "true" => return Err(XML.into()),
                            _ => {}
                        }
                    }
                    editable |=
                        n.class.contains("EditText") || n.class.contains("AutoCompleteTextView");
                    if !own
                        || (settings_action && editable)
                        || n.class.contains("WebView") && settings_action
                        || n.id.ends_with("/alertTitle")
                        || n.id.ends_with("/buttonPanel")
                        || n.id.ends_with("/parentPanel")
                    {
                        return Err(XML.into());
                    }
                    if !checkable {
                        n.checked = None;
                    } else if n.checked.is_none() {
                        return Err(XML.into());
                    }
                    if !settings_action {
                        if sensitive_panel(&n.label)
                            || sensitive_panel(&desc)
                            || sensitive_panel(&n.id)
                        {
                            return Err(XML.into());
                        }
                        n.opaque = editable
                            || n.class.contains("WebView")
                            || n.parent.is_some_and(|i| nodes[i].opaque);
                    }
                    if n.label.is_empty() {
                        n.label = desc;
                    }
                    if n.opaque {
                        n.label.clear();
                        n.clickable = false;
                        n.scrollable = false;
                    }
                    stack.push(nodes.len());
                    nodes.push(n);
                }
                Event::End(el) if el.name().as_ref() == "node" => {
                    stack.pop().ok_or(XML)?;
                }
                Event::End(el) if el.name().as_ref() == "hierarchy" && stack.is_empty() => {
                    closed = true
                }
                Event::Text(t) if t.as_ref().trim().is_empty() => {}
                Event::Eof => break,
                _ => return Err(XML.into()),
            }
        }
        let root = nodes.first().and_then(|n| n.area).ok_or(XML)?;
        // 普通应用的可见区域可能从状态栏下方开始。设置修改仍要求原点一致。
        if !closed
            || root.left != 0
            || (settings_action && root.top != 0)
            || root.top > root.bottom / 8
            || root.width() < 300
            || root.height() < 480
        {
            return Err(XML.into());
        }
        Ok(Self {
            nodes,
            root,
            rotation: rotation.ok_or(XML)?,
        })
    }
    pub fn has(&self, text: &str) -> bool {
        !text.is_empty()
            && self
                .nodes
                .iter()
                .any(|n| n.label.eq_ignore_ascii_case(text) && n.area.is_some())
    }
    pub fn has_any(&self, labels: &[&str]) -> bool {
        labels.iter().any(|t| self.has(t))
    }
    fn visible(&self, n: &Node) -> bool {
        !n.opaque && n.area.is_some_and(|a| self.root.contains(a))
    }

    fn selected(&self, n: &Node) -> bool {
        let mut node = Some(n);
        while let Some(v) = node {
            if v.scrollable || v.area.is_some_and(|a| a.height() > self.root.height() / 4) {
                break;
            }
            if v.selected {
                return true;
            }
            node = v.parent.map(|i| &self.nodes[i]);
        }
        false
    }

    fn selected_tab(&self, n: &Node) -> bool {
        if !self.selected(n) {
            return false;
        }
        let mut node = Some(n);
        while let Some(v) = node {
            if v.scrollable {
                break;
            }
            let id = v.id.rsplit('/').next().unwrap_or_default();
            if id
                .split('_')
                .any(|s| matches!(s, "tab" | "tabs" | "tabbar" | "navigation"))
                || v.class.ends_with("TabLayout")
                || v.class.ends_with("TabWidget")
                || v.class.ends_with("BottomNavigationView")
            {
                return true;
            }
            node = v.parent.map(|i| &self.nodes[i]);
        }
        false
    }

    // 自定义标题和标签只供本机展示，不作为模型文本输入、可点击菜单或到达依据。
    pub fn local_current(&self) -> Vec<&str> {
        let mut values = Vec::new();
        for n in &self.nodes {
            if !self.visible(n)
                || n.label.is_empty()
                || menu_label(&n.label)
                || n.label.chars().count() > 32
                || n.label.chars().any(|c| {
                    c.is_control()
                        || matches!(c, '@' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
                || super::policy::sensitive(&n.label)
                || values.contains(&n.label.as_str())
            {
                continue;
            }
            let id = n.id.rsplit('/').next().unwrap_or_default();
            let title = matches!(
                id,
                "title"
                    | "tv_title"
                    | "page_title"
                    | "toolbar_title"
                    | "action_bar_title"
                    | "title_text"
            ) || n.parent.is_some_and(|i| {
                let bar = &self.nodes[i];
                bar.class.ends_with("Toolbar")
                    || bar.id.ends_with("/toolbar")
                    || bar.id.ends_with("/action_bar")
            });
            if (title && self.title_node(n)) || self.selected_tab(n) {
                values.push(n.label.as_str());
                if values.len() == 3 {
                    break;
                }
            }
        }
        values
    }

    // 标题和当前标签是到达证据，普通列表项出现不代表已经进入。
    pub fn current(&self) -> Vec<&str> {
        let mut values = Vec::new();
        for n in &self.nodes {
            if self.visible(n)
                && menu_label(&n.label)
                && (self.selected(n) || self.title_node(n))
                && !values.contains(&n.label.as_str())
            {
                values.push(n.label.as_str());
                if values.len() == 3 {
                    break;
                }
            }
        }
        values
    }

    pub fn labels(&self) -> Vec<&str> {
        let mut labels = vec![];
        for n in &self.nodes {
            if self.visible(n) && menu_label(&n.label) && !labels.contains(&n.label.as_str()) {
                labels.push(n.label.as_str());
                if labels.len() == 24 {
                    break;
                }
            }
        }
        labels
    }

    pub fn menus(&self) -> Vec<MenuItem> {
        let mut items = vec![];
        for n in &self.nodes {
            if !self.visible(n) || !n.enabled || !navigation_label(&n.label) || self.selected(n) {
                continue;
            }
            let mut node = Some(n);
            while let Some(row) = node {
                if row.scrollable || row.opaque || adjustable(row) {
                    break;
                }
                if row.clickable {
                    let Some(area) = row.area.filter(|a| {
                        self.root.contains(*a)
                            && a.width() >= 16
                            && a.height() >= 16
                            && a.center().1 >= self.root.height() / 20
                            && a.center().1 < self.root.top + self.root.height() * 97 / 100
                            && a.height() < self.root.height() / 5
                            && n.area.is_some_and(|b| a.contains(b))
                    }) else {
                        break;
                    };
                    // 不点击带有子开关、编辑框、第二个点击目标或多个导航标签的整行。
                    if row.enabled
                        && (row.label.is_empty() || row.label == n.label)
                        && !self.nodes.iter().any(|other| {
                            !std::ptr::eq(row, other)
                                && other.area.is_some_and(|b| {
                                    area.overlaps(b)
                                        && (other.opaque
                                            || (other.clickable && !other.scrollable)
                                            || adjustable(other)
                                            || (area.contains(b)
                                                && !other.label.is_empty()
                                                && other.label != n.label))
                                })
                        })
                    {
                        let item = MenuItem {
                            label: n.label.clone(),
                            area,
                        };
                        if !items.contains(&item) {
                            items.push(item);
                        }
                    }
                    break;
                }
                node = row.parent.map(|i| &self.nodes[i]);
            }
        }
        // 同名或重叠候选没有唯一落点。
        items
            .iter()
            .filter(|item| {
                items
                    .iter()
                    .filter(|other| {
                        other.label.eq_ignore_ascii_case(&item.label)
                            || other.area.overlaps(item.area)
                    })
                    .count()
                    == 1
            })
            .take(24)
            .cloned()
            .collect()
    }

    // 设置首页也会列出“显示”等条目。仅认可顶部、非列表项的标题。
    fn title_node(&self, n: &Node) -> bool {
        if !self.visible(n)
            || !n.area.is_some_and(|a| {
                a.top < self.root.top + self.root.height() / 4
                    && a.height() < self.root.height() / 4
            })
            || n.clickable
            || n.scrollable
            || n.checked.is_some()
            || switch(n)
        {
            return false;
        }
        let mut parent = n.parent;
        while let Some(i) = parent {
            let ancestor = &self.nodes[i];
            if ancestor.clickable || ancestor.scrollable {
                return false;
            }
            parent = ancestor.parent;
        }
        true
    }
    pub fn title(&self, labels: &[&str]) -> bool {
        self.nodes
            .iter()
            .any(|n| labels.iter().any(|s| n.label.eq_ignore_ascii_case(s)) && self.title_node(n))
    }
    fn safe(&self, area: Area) -> bool {
        self.root.contains(area)
            && area.top >= self.root.height() / 16
            && area.bottom <= self.root.height() * 9 / 10
            && area.width() >= 16
            && area.height() >= 16
    }
    fn find(&self, matches: impl Fn(&str) -> bool) -> Option<Control> {
        let mut candidates = vec![];
        for n in self.nodes.iter().filter(|n| switch(n)) {
            let Some(area) = n.area.filter(|a| self.safe(*a)) else {
                continue;
            };
            let Some(value) = n.checked else { continue };
            let mut p = Some(n);
            let mut found = false;
            let mut clickable = false;
            while let Some(row) = p {
                let Some(bounds) = row
                    .area
                    .filter(|b| b.contains(area) && b.height() <= self.root.height() / 5)
                else {
                    break;
                };
                if self
                    .nodes
                    .iter()
                    .filter(|v| switch(v) && v.area.is_some_and(|b| bounds.contains(b)))
                    .count()
                    != 1
                {
                    break;
                }
                if row.enabled && row.clickable {
                    clickable = true;
                }
                if self.nodes.iter().any(|v| {
                    matches(&v.label)
                        && v.area.is_some_and(|b| {
                            bounds.contains(b)
                                && area.center().1.abs_diff(b.center().1)
                                    <= area.height().max(b.height())
                        })
                }) {
                    found = true;
                }
                p = row.parent.map(|i| &self.nodes[i]);
            }
            if found {
                candidates.push(Control {
                    area,
                    value,
                    clickable: clickable && n.enabled,
                });
            }
        }
        (candidates.len() == 1).then(|| candidates[0])
    }
    pub fn dark(&self) -> Option<Control> {
        self.find(dark_text)
    }
    pub fn notification(&self, name: &str) -> Option<Control> {
        self.find(|s| notification_text(s, name))
            .filter(|c| c.area.top < self.root.height() * 2 / 3)
    }
    fn scroll_list(&self) -> Option<(&Node, Area)> {
        let mut lists = self
            .nodes
            .iter()
            .filter(|n| n.scrollable && n.enabled)
            .filter_map(|n| Some((n, n.area?)))
            .filter(|(_, a)| {
                self.root.contains(*a)
                    && a.height() > self.root.height() / 3
                    && a.width() > self.root.width() / 2
            });
        let list = lists.next()?;
        lists.next().is_none().then_some(list)
    }
    pub fn scroll(&self) -> Option<(u32, u32, u32)> {
        self.scroll_list().map(|(_, list)| list.swipe())
    }
    pub fn page_scroll(&self) -> Option<(u32, u32, u32)> {
        let (node, list) = self.scroll_list()?;
        if !matches!(
            node.class.rsplit('.').next()?,
            "ListView" | "RecyclerView" | "ScrollView" | "NestedScrollView" | "GridView"
        ) {
            return None;
        }
        let (x, from, to) = list.swipe();
        let track = Area {
            left: x,
            right: x + 1,
            top: to,
            bottom: from + 1,
        };
        if self
            .nodes
            .iter()
            .any(|n| (n.opaque || adjustable(n)) && n.area.is_some_and(|a| a.overlaps(track)))
        {
            return None;
        }
        Some((x, from, to))
    }
    pub fn summary(&self) -> Vec<serde_json::Value> {
        // 仅发送已知设置名和本地识别的开关状态，拒绝任意屏幕文字。
        let mut values = Vec::new();
        for s in [
            "显示",
            "显示和亮度",
            "显示与亮度",
            "亮度",
            "自动亮度",
            "自动调节",
            "深色模式",
            "深色主题",
            "浅色",
            "深色",
            "夜间模式",
            "护眼模式",
            "屏幕刷新率",
            "屏幕分辨率",
            "休眠",
            "字体大小",
            "字体与显示大小",
            "省电模式",
            "超级省电模式",
            "电池",
            "自动开启",
            "允许通知",
            "通知管理",
            "通知方式",
            "应用通知",
            "Display",
            "Dark theme",
            "Dark mode",
            "Battery Saver",
            "Allow notifications",
            "Brightness level",
        ] {
            if self.has(s) {
                values.push(
                    serde_json::json!({"label":s,"checked":self.find(|v|v==s).map(|c|c.value)}),
                );
            }
        }
        values
    }
    // 只截取已知设置行，不会把整页、键盘、导航栏或相邻聊天内容交给模型。
    pub fn crop(&self, png: &[u8], name: Option<&str>) -> Result<Vec<u8>> {
        let mut rows = self
            .nodes
            .iter()
            .filter(|n| match name {
                Some(app) => notification_text(&n.label, app),
                None => dark_text(&n.label),
            })
            .filter_map(|n| n.area)
            .filter(|a| self.safe(*a) && a.height() < self.root.height() / 9);
        let label = rows.next().ok_or(IMAGE)?;
        if rows.next().is_some() {
            return Err(IMAGE.into());
        }
        let margin = label.height() / 2;
        let area = Area {
            left: self.root.width() / 32,
            right: self.root.width() * 31 / 32,
            top: label.top.saturating_sub(margin),
            bottom: label.bottom + margin,
        };
        if !self.safe(area) {
            return Err(IMAGE.into());
        }
        crop_pixels(png, self.root, area)
    }
}

// 画面坐标、预览和实际输入共享同一个映射。只发送用户看过的那份 PNG。
pub(super) struct Frame {
    pub width: u32,
    pub height: u32,
    bounds: Area,
    pixels: Vec<u8>,
}

impl Frame {
    pub fn screen(png: &[u8]) -> Result<Self> {
        let mut decoder = Decoder::new(Cursor::new(png));
        decoder.set_ignore_text_chunk(true);
        decoder.set_ignore_iccp_chunk(true);
        let info = decoder.read_header_info().map_err(|_| IMAGE)?;
        let (w, h) = (info.width, info.height);
        if !(300..=8192).contains(&w.min(h)) || !(480..=8192).contains(&w.max(h)) {
            return Err(IMAGE.into());
        }
        let root = Area {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let inset = w.min(h) / 16;
        let side = if w > h { inset } else { 0 };
        let bounds = Area {
            left: side,
            top: inset,
            right: w - side,
            bottom: h - inset,
        };
        read_pixels(png, root, bounds)
    }

    pub fn png(&self) -> Result<Vec<u8>> {
        encode(self.width, self.height, &self.pixels)
    }

    pub fn same_shape(&self, other: &Self) -> bool {
        self.bounds == other.bounds && self.width == other.width && self.height == other.height
    }

    // 仅为本地操作确认标出落点，标记不会进入模型看到的截图。
    pub fn marked(&self, points: &[(u32, u32)]) -> Result<Vec<u8>> {
        let mut pixels = self.pixels.clone();
        for &(x, y) in points {
            self.device_point(x, y)?;
            for row in y.saturating_sub(18)..=(y + 18).min(self.height - 1) {
                for col in x.saturating_sub(18)..=(x + 18).min(self.width - 1) {
                    let r = row.abs_diff(y).pow(2) + col.abs_diff(x).pow(2);
                    if (100..=324).contains(&r) {
                        let i = ((row * self.width + col) * 3) as usize;
                        let color = if (144..=256).contains(&r) {
                            [232, 30, 60]
                        } else {
                            [255; 3]
                        };
                        pixels[i..i + 3].copy_from_slice(&color);
                    }
                }
            }
        }
        encode(self.width, self.height, &pixels)
    }

    pub fn device_point(&self, x: u32, y: u32) -> Result<(u32, u32)> {
        if x >= self.width || y >= self.height {
            return Err("模型返回的坐标超出截图，未操作".into());
        }
        Ok((
            self.bounds.left + x * self.bounds.width() / self.width,
            self.bounds.top + y * self.bounds.height() / self.height,
        ))
    }

    // 忽略小范围动画，但落点附近的变化单独核对。
    pub fn matches(&self, fresh: &Self, points: &[(u32, u32)]) -> bool {
        if self.bounds != fresh.bounds || self.width != fresh.width || self.height != fresh.height {
            return false;
        }
        // 整帧核对忽略顶部 15% 的通知横幅/状态栏区域和底部 3% 手势条，允许 8% 像素变化；
        // 落点附近仍按原阈值严格核对，横幅遮住目标或页面整体切换时仍会判定为变化。
        let stable = |area: Area, skip_top: u32, skip_bottom: u32, divisor: u32| {
            let mut changed = 0;
            let limit = (area.width() * area.height()) / divisor;
            let bottom = area.bottom.min(skip_bottom);
            for y in area.top.max(skip_top)..bottom {
                for x in area.left..area.right {
                    let i = ((y * self.width + x) * 3) as usize;
                    if (i..i + 3).any(|k| self.pixels[k].abs_diff(fresh.pixels[k]) > 24) {
                        changed += 1;
                        if changed > limit {
                            return false;
                        }
                    }
                }
            }
            true
        };
        stable(
            Area {
                left: 0,
                top: 0,
                right: self.width,
                bottom: self.height,
            },
            self.height * 15 / 100,
            self.height * 97 / 100,
            12,
        ) && points.iter().all(|&(x, y)| {
            x < self.width
                && y < self.height
                && stable(
                    Area {
                        left: x.saturating_sub(28),
                        right: (x + 29).min(self.width),
                        top: y.saturating_sub(28),
                        bottom: (y + 29).min(self.height),
                    },
                    0,
                    self.height,
                    33,
                )
        })
    }

    // 会话标题或短消息只占全屏很小的面积。逐块复核：忽略顶部状态栏（时钟、信号、电量）
    // 和底部手势条附近的细小动画，并容许窄输入光标闪烁（高分辨率下约 6-8 像素宽）。
    // 真实的新消息、标题或输入框文字变化会横跨更多列。
    pub fn same_message(&self, fresh: &Self) -> bool {
        if self.bounds != fresh.bounds || self.width != fresh.width || self.height != fresh.height {
            return false;
        }
        let top = self.height * 3 / 100;
        let bottom = self.height * 97 / 100;
        for top_row in (0..self.height).step_by(48) {
            let start = top_row.max(top);
            let end = (top_row + 48).min(self.height).min(bottom);
            if start >= end {
                continue;
            }
            for left in (0..self.width).step_by(48) {
                let mut columns = 0u64;
                let mut changed = 0;
                for y in start..end {
                    for x in left..(left + 48).min(self.width) {
                        let i = ((y * self.width + x) * 3) as usize;
                        if (i..i + 3).any(|k| self.pixels[k].abs_diff(fresh.pixels[k]) > 24) {
                            columns |= 1 << (x - left);
                            changed += 1;
                        }
                    }
                }
                if changed > 24 && columns.count_ones() > 8 {
                    return false;
                }
            }
        }
        true
    }
}

fn crop_pixels(png: &[u8], root: Area, area: Area) -> Result<Vec<u8>> {
    read_pixels(png, root, area)?.png()
}

fn read_pixels(png: &[u8], root: Area, area: Area) -> Result<Frame> {
    let mut decoder = Decoder::new(Cursor::new(png));
    decoder.set_limits(png::Limits {
        bytes: 64 * 1024 * 1024,
    });
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|_| IMAGE)?;
    let info = reader.info();
    // 部分系统的 UIAutomator 边界终止于导航栏上沿。仅接受同宽、同原点且
    // 原始截图覆盖整个控件区域的情况，此时无需缩放或推算坐标。
    if info.width != root.width()
        || info.height < root.height()
        || info.height > root.height() + root.height() / 8
        || info.animation_control.is_some()
    {
        return Err(IMAGE.into());
    }
    let len = reader
        .output_buffer_size()
        .filter(|n| *n <= 48 * 1024 * 1024)
        .ok_or(IMAGE)?;
    let mut pixels = vec![0; len];
    let frame = reader.next_frame(&mut pixels).map_err(|_| IMAGE)?;
    let channels = match frame.color_type {
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        _ => return Err(IMAGE.into()),
    };
    let long = area.width().max(area.height());
    let width = area.width() * 1440.min(long) / long;
    let height = area.height() * 1440.min(long) / long;
    let mut bytes = Vec::with_capacity((width * height * 3) as usize);
    let mut min = 255;
    let mut max = 0;
    for row in 0..height {
        let y = area.top + row * area.height() / height;
        for col in 0..width {
            let x = area.left + col * area.width() / width;
            let i = y as usize * frame.line_size + x as usize * channels;
            let rgb = pixels.get(i..i + 3).ok_or(IMAGE)?;
            if channels == 4 && pixels.get(i + 3) != Some(&255) {
                return Err(IMAGE.into());
            }
            for &v in rgb {
                min = min.min(v);
                max = max.max(v);
            }
            bytes.extend_from_slice(rgb);
        }
    }
    if max.saturating_sub(min) < 30 {
        return Err(IMAGE.into());
    }
    Ok(Frame {
        width,
        height,
        bounds: area,
        pixels: bytes,
    })
}

fn encode(width: u32, height: u32, bytes: &[u8]) -> Result<Vec<u8>> {
    let mut png = vec![];
    let mut encoder = Encoder::new(&mut png, width, height);
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|_| IMAGE)?;
    writer.write_image_data(bytes).map_err(|_| IMAGE)?;
    writer.finish().map_err(|_| IMAGE)?;
    Ok(png)
}

pub(super) fn sample() -> Result<(Vec<u8>, String)> {
    let mut colors = [
        ("red", [255, 0, 0]),
        ("green", [0, 255, 0]),
        ("blue", [0, 0, 255]),
        ("yellow", [255, 255, 0]),
    ];
    let nonce = uuid::Uuid::new_v4();
    for i in 1..colors.len() {
        colors.swap(i, nonce.as_bytes()[i] as usize % (i + 1));
    }
    let row = colors
        .iter()
        .flat_map(|(_, rgb)| rgb.repeat(72))
        .collect::<Vec<_>>();
    let answer = colors.map(|(name, _)| name).join(",");
    Ok((encode(288, 96, &row.repeat(96))?, answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32) -> Frame {
        Frame {
            width,
            height,
            bounds: Area {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            pixels: vec![10; (width * height * 3) as usize],
        }
    }

    fn paint(frame: &mut Frame, x0: u32, x1: u32, y0: u32, y1: u32) {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * frame.width + x) * 3) as usize;
                frame.pixels[i..i + 3].copy_from_slice(&[250, 250, 250]);
            }
        }
    }

    #[test]
    fn same_message_tolerates_cursor_and_status_bar() {
        let base = frame(480, 480);
        let mut fresh = frame(480, 480);
        // 输入框里 6 像素宽的光标闪烁
        paint(&mut fresh, 100, 106, 200, 240);
        // 顶部状态栏时钟变化
        paint(&mut fresh, 380, 440, 0, 8);
        assert!(base.same_message(&fresh));
    }

    #[test]
    fn same_message_detects_real_message_change() {
        let base = frame(480, 480);
        let mut fresh = frame(480, 480);
        paint(&mut fresh, 100, 200, 200, 230);
        assert!(!base.same_message(&fresh));
    }

    #[test]
    fn matches_tolerates_notification_banner_but_not_page_change() {
        let base = frame(480, 480);
        let mut banner = frame(480, 480);
        // 顶部通知横幅（位于忽略的顶部 15% 区域内）
        paint(&mut banner, 0, 480, 20, 70);
        assert!(base.matches(&banner, &[]));
        // 页面主体大面积变化仍判定为变化
        let mut page = frame(480, 480);
        paint(&mut page, 0, 480, 200, 320);
        assert!(!base.matches(&page, &[]));
        // 落点附近的小范围变化即使整帧通过也要拦截
        let mut spot = frame(480, 480);
        paint(&mut spot, 100, 120, 200, 220);
        assert!(base.matches(&spot, &[]));
        assert!(!base.matches(&spot, &[(110, 210)]));
    }
}
