// Values independently recovered from the exact installed Hxq DEX.
pub(super) const API_ROOT: &str = "https://hxqapi.hiyun.tv";
pub(super) const VERSION: &str = "6.9";
pub(super) const VERSION_CODE: &str = "a_8350";
pub(super) const CHANNEL: &str = "qq";
pub(super) const DEVICE_MODEL: &str = "25128PNA1C";
pub(super) const MANUFACTURER: &str = "Xiaomi";
pub(super) const OS_VERSION: &str = "17";
pub(super) const API_UA: &str = "HanjuTV/6.9 (25128PNA1C; Android 17; Scale/2.00)";
pub(super) const DATA_SALT: &str = "34F9Q53w/HJW8E6Q";
pub(super) const SIGN_SALT: &str = "2E159Q/Z8979WckQ";
pub(super) const REFER: &str = "rSwCIIUMYCiHZXIVfgxlxylE9eGqfmwMg5V8mRSBB55vN8P3bNpXkUrv9MFhYOvm";
pub(super) const CDN_BASE: &str = "https://voldn-ser01.51touxiang.com";
pub(super) const MEDIA_UA: &str = "tdc.8350";
pub(super) const SURNAMES: &str =
    "金李朴崔郑姜赵尹张韩吴申黄安宋柳车全高许洪文河南白权元徐蔡成罗裴朱";
pub(super) const UID_KEY: [u8; 16] = [
    102, 51, 52, 57, 119, 103, 104, 104, 101, 55, 56, 52, 116, 113, 119, 104,
];
pub(super) const UID_IV: [u8; 16] = [
    100, 51, 119, 56, 104, 102, 57, 52, 102, 105, 100, 107, 51, 56, 108, 107,
];
pub(super) const SOURCE_KEY: [u8; 16] = [
    101, 50, 51, 50, 48, 97, 48, 99, 53, 99, 55, 51, 50, 48, 97, 57,
];
pub(super) const SOURCE_IV: [u8; 16] = [
    99, 102, 57, 57, 49, 54, 55, 102, 49, 102, 48, 56, 55, 52, 55, 53,
];
pub(super) const CARRIERS: [&str; 3] = [
    "npHKizhZnQPBj4i_b07o",
    "MexJZ4EcjqR8Yn1uw_i3",
    "PIeNuuJuDVVutWUwycHi",
];
pub(super) const CLASSES: [(&str, &str); 5] = [
    ("rank", "排行榜"),
    ("1", "韩剧"),
    ("2", "综艺"),
    ("3", "电影"),
    ("star", "明星"),
];
pub(super) const RANKS: [(i32, &str); 22] = [
    (1, "日播榜"),
    (31, "周播榜"),
    (2, "月播榜"),
    (4, "2026年榜"),
    (38, "2025年榜"),
    (34, "2024年榜"),
    (35, "2023年榜"),
    (36, "2022年榜"),
    (20, "2021年榜"),
    (18, "2020年榜"),
    (5, "2019年榜"),
    (39, "热搜榜"),
    (22, "热剧榜"),
    (3, "高分榜"),
    (9, "口碑榜"),
    (21, "好评榜"),
    (13, "高甜榜"),
    (15, "高虐榜"),
    (12, "爱情榜"),
    (7, "古言榜"),
    (10, "悬疑榜"),
    (16, "奇幻榜"),
];
pub(super) const CATEGORIES_1: [(&str, &str); 26] = [
    ("全部", "-1"),
    ("青春校园", "5"),
    ("都市爱情", "6"),
    ("偶像恋爱", "7"),
    ("短篇网剧", "8"),
    ("宫廷古装", "9"),
    ("科幻异能", "10"),
    ("优质动漫", "83"),
    ("奇幻穿越", "11"),
    ("律政检法", "12"),
    ("警匪动作", "13"),
    ("恐怖惊悚", "82"),
    ("悬疑刑侦", "14"),
    ("情景喜剧", "15"),
    ("家庭情感", "16"),
    ("职场医疗", "17"),
    ("虐恋情深", "18"),
    ("战争历史", "80"),
    ("特辑花絮", "19"),
    ("灾难", "95"),
    ("剧情", "96"),
    ("成长治愈", "98"),
    ("轻喜剧", "99"),
    ("复仇爽剧", "101"),
    ("奇幻异能", "64"),
    ("奇幻冒险", "66"),
];
pub(super) const CATEGORIES_2: [(&str, &str); 13] = [
    ("全部", "-1"),
    ("娱乐搞笑", "20"),
    ("真人秀", "21"),
    ("烧脑推理", "24"),
    ("脱口秀", "29"),
    ("旅游冒险", "22"),
    ("地方美食", "23"),
    ("Idol团综", "25"),
    ("明星选秀", "26"),
    ("美妆频道", "27"),
    ("音乐放送", "28"),
    ("好物推荐", "84"),
    ("颁奖大赏", "30"),
];
pub(super) const CATEGORIES_3: [(&str, &str); 20] = [
    ("全部", "-1"),
    ("剧情", "31"),
    ("爱情", "32"),
    ("伦理", "33"),
    ("动作", "34"),
    ("犯罪", "35"),
    ("动画", "77"),
    ("恐怖", "41"),
    ("灾难", "36"),
    ("喜剧", "37"),
    ("奇幻", "44"),
    ("悬疑", "40"),
    ("文艺", "39"),
    ("科幻", "43"),
    ("历史", "38"),
    ("战争", "42"),
    ("亲情", "78"),
    ("日本", "79"),
    ("励志", "97"),
    ("谍战", "102"),
];
