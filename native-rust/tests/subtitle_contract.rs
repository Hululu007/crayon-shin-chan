use base64::Engine;
use crayon_core::subtitle::{MAX_SUBTITLE_BYTES, SubtitleTrack};
use serde_json::json;

fn uri(bytes: &[u8]) -> String {
    format!(
        "data:text/vtt;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

#[test]
fn native_subtitles_are_bounded_validated_and_preserved_as_vtt() {
    let address = uri(b"WEBVTT\n\n00:00.000 --> 00:01.000\nhello\n");
    let track = SubtitleTrack::from_spider(&json!({"subt":address,"subf":"/vtt/utf-8"}))
        .unwrap()
        .unwrap();
    assert_eq!(track.url, address);
    assert_eq!(track.kind, "vtt");
    assert!(SubtitleTrack::from_spider(&json!({})).unwrap().is_none());
    assert!(
        SubtitleTrack::from_spider(&json!({"subt":""}))
            .unwrap()
            .is_none()
    );
    let serialized = serde_json::to_value(&track).unwrap();
    assert_eq!(
        SubtitleTrack::from_result(&json!({"subtitle":serialized})).unwrap(),
        Some(track)
    );
}

#[test]
fn subtitles_cannot_inject_urls_scripts_or_invalid_text_into_the_bridge() {
    for payload in [
        json!({"subt":"https://subtitle.invalid/file.vtt"}),
        json!({"subt":"data:text/html;base64,V0VCVlRU"}),
        json!({"subt":uri(b"<script>alert(1)</script>")}),
        json!({"subt":uri(b"WEBVTT\n\xff")}),
        json!({"subt":uri(b"WEBVTT\n\0")}),
        json!({"subt":uri(b"WEBVTTbad\n")}),
        json!({"subt":uri(b"WEBVTT\n"),"subf":"/ass/utf-8"}),
        json!({"subt":uri(&vec![b'x'; MAX_SUBTITLE_BYTES + 1])}),
    ] {
        assert!(SubtitleTrack::from_spider(&payload).is_err());
    }
    assert!(
        SubtitleTrack::from_result(
            &json!({"subtitle":{"url":uri(b"WEBVTT\n"),"kind":"html","label":"字幕"}})
        )
        .is_err()
    );
}

fn text(track: &SubtitleTrack) -> String {
    let raw = track.url.strip_prefix("data:text/vtt;base64,").unwrap();
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(raw)
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn native_text_subtitles_convert_vtt_and_srt_to_plain_safe_webvtt() {
    let input = "\u{feff}WEBVTT fixture\r\n\r\nNOTE retained only as a comment\r\nignored\r\n\r\nintro\r\n00:01.000 --> 00:02.500 align:start line:90%\r\n<b>你好</b> &amp; <i>world</i>\r\nsecond line\r\n";
    let vtt = SubtitleTrack::from_text(input, "/vtt/utf-8", "中文").unwrap();
    assert_eq!(vtt.kind, "vtt");
    assert_eq!(vtt.label, "中文");
    assert_eq!(
        text(&vtt),
        "WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.500\n你好 &amp; world\nsecond line\n"
    );
    vtt.validate().unwrap();
    let srt=SubtitleTrack::from_text("1\r\n00:00:01,250 --> 00:00:02,500\r\n<font color=\"#ffffff\">字幕 &lt;文字&gt;</font>\r\n\r\n2\r\n01:02:03,000 --> 01:02:04,123\r\n结束\r\n","SRT","English").unwrap();
    assert_eq!(
        text(&srt),
        "WEBVTT\n\n1\n00:00:01.250 --> 00:00:02.500\n字幕 &lt;文字&gt;\n\n2\n01:02:03.000 --> 01:02:04.123\n结束\n"
    );
    srt.validate().unwrap();
}

#[test]
fn native_text_subtitles_convert_ass_and_ssa_events_with_commas_and_overrides() {
    let input = r"[Script Info]
Title: fixture
[V4+ Styles]
Format: Name, Fontname, Fontsize
Style: Default,Arial,20
[Events]
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
Comment: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,ignored
Dialogue: 0,0:00:01.23,0:00:02.50,Default,,0,0,0,,{\an8\i1}你好, world{\i0}\N第二行\h文字
Dialogue: 1,0:00:01.50,0:00:03.00,Default,,0,0,0,,重叠字幕
";
    let ass = SubtitleTrack::from_text(input, "ass", "ASS").unwrap();
    assert_eq!(
        text(&ass),
        "WEBVTT\n\n1\n00:00:01.230 --> 00:00:02.500\n你好, world\n第二行&nbsp;文字\n\n2\n00:00:01.500 --> 00:00:03.000\n重叠字幕\n"
    );
    ass.validate().unwrap();
    let ssa=SubtitleTrack::from_text("[Events]\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: Marked=0,0:00:00.00,0:00:01.00,Default,,0,0,0,,旧字幕,带逗号\n","/ssa/utf-8","SSA").unwrap();
    assert!(text(&ssa).contains("旧字幕,带逗号"));
    let reordered = SubtitleTrack::from_text(
        "[Events]\nFormat: End, Text, Start\nDialogue: 0:00:02.00,逗号,保留,0:00:01.00\n",
        "ssa",
        "reordered",
    )
    .unwrap();
    assert!(text(&reordered).contains("逗号,保留"));
}

#[test]
fn text_subtitles_reject_invalid_time_control_markup_and_format() {
    for (format, input) in [
        ("srt", "1\n00:60:00,000 --> 00:61:00,000\nbad\n"),
        ("vtt", "WEBVTT\n\n00:00.000 --> 00:00.000\nbad\n"),
        ("srt", "1\n00:00:02,000 --> 00:00:01,000\nbad\n"),
        (
            "vtt",
            "WEBVTT\n\n00:00.000 --> 00:01.000\n<script>private-subtitle-text</script>\n",
        ),
        (
            "srt",
            "1\n00:00:00,000 --> 00:00:01,000\n<img src=private-subtitle-text onerror=alert(1)>\n",
        ),
        (
            "vtt",
            "WEBVTT\n\nSTYLE\n::cue { background:url(https://private.invalid) }\n",
        ),
        (
            "ass",
            "[Events]\nDialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,{\\p1}m 0 0 l 1 1\n",
        ),
        (
            "ass",
            "[Events]\nDialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,<script>private-subtitle-text</script>\n",
        ),
        ("vtt", "WEBVTT\n\n00:00.000 --> 00:01.000\nbad\0text\n"),
        (
            "vtt",
            "WEBVTT\n\n00:00.000 --> 00:01.000 onclick:evil\ntext\n",
        ),
        (
            "ass",
            "[Events]\nFormat: Layer, Start, Start, Text\nDialogue: 0,0:00:00.00,0:00:01.00,text\n",
        ),
        ("html", "WEBVTT\n"),
    ] {
        let error = SubtitleTrack::from_text(input, format, "字幕").unwrap_err();
        assert!(!format!("{error:#}").contains("private-subtitle-text"));
    }
    assert!(SubtitleTrack::from_text("WEBVTT\n", "vtt", "bad\nlabel").is_err());
    assert!(SubtitleTrack::from_text("WEBVTT\n", "vtt", &"x".repeat(129)).is_err());
    let malformed = uri(b"WEBVTT\n\n00:02.000 --> 00:01.000\nbad\n");
    assert!(
        SubtitleTrack::from_result(
            &json!({"subtitle":{"url":malformed,"kind":"vtt","label":"字幕"}})
        )
        .is_err()
    );
}

#[test]
fn native_text_subtitle_limits_apply_before_and_after_safe_normalization() {
    assert!(SubtitleTrack::from_text(&"x".repeat(MAX_SUBTITLE_BYTES + 1), "srt", "字幕").is_err());
    let text = format!(
        "1\n00:00:00,000 --> 00:00:01,000\n{}\n",
        "&".repeat(MAX_SUBTITLE_BYTES / 2)
    );
    assert!(SubtitleTrack::from_text(&text, "srt", "字幕").is_err());
    assert!(
        SubtitleTrack::from_text(
            "1\n999999999999999999999999:00:00,000 --> 999999999999999999999999:00:01,000\ntext\n",
            "srt",
            "字幕"
        )
        .is_err()
    );
}

#[test]
fn text_subtitle_entities_and_ass_blank_lines_stay_inside_one_safe_cue() {
    let srt = SubtitleTrack::from_text(
        "1\n00:00:00,000 --> 00:00:01,000\n&#60;script&#62; &#39; &#x4e2d; &raw\n",
        "application/x-subrip; charset=utf-8",
        "字幕",
    )
    .unwrap();
    assert!(text(&srt).contains("&lt;script&gt; ' 中 &amp;raw"));
    let vtt = SubtitleTrack::from_text(
        "WEBVTT\n\n00:00.000 --> 00:02.000\none<00:01.000>two\n",
        "text/vtt",
        "vtt",
    )
    .unwrap();
    assert!(text(&vtt).contains("onetwo"));
    let ass = SubtitleTrack::from_text(
        "[Events]\nDialogue: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,one\\N\\Ntwo\n",
        "text/x-ssa; charset=utf-8",
        "SSA",
    )
    .unwrap();
    assert!(text(&ass).contains("one\n&nbsp;\ntwo"));
    ass.validate().unwrap();
    for entity in ["&#0;", "&#x0a;", "&#x110000;", "&#xD800;"] {
        let input = format!("1\n00:00:00,000 --> 00:00:01,000\n{entity}\n");
        assert!(SubtitleTrack::from_text(&input, "srt", "字幕").is_err());
    }
}
