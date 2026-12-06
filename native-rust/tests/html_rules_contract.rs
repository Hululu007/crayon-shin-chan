use crayon_core::{
    catalogue::Catalogue, html_rules, media::Media, sources::Sources, storage::Store,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn detail(input: &str) -> Value {
    let site = json!({
        "key":"web","name":"HTML fixture","type":1,"api":"https://source.invalid/search",
        "rules":{"detailName":"h1&&Text","playList":".line","playItem":"a"}
    });
    html_rules::detail(
        input,
        &site,
        "https://source.invalid/detail/42.html?from=list",
    )
    .unwrap()
}

#[test]
fn detail_resolves_relative_episode_urls_against_the_detail_page() {
    let detail = detail(
        r#"<h1>Fixture</h1><div class="line">
        <a href="/media/root.m3u8">Root</a>
        <a href="../media/parent.m3u8">Parent</a>
        <a href="episode.mp4">Sibling</a>
        <a href="?play=3&amp;token=a%2Fb+keep">Query</a>
        </div>"#,
    );
    let episodes = detail["lines"][0]["episodes"].as_array().unwrap();
    let expected = [
        "https://source.invalid/media/root.m3u8",
        "https://source.invalid/media/parent.m3u8",
        "https://source.invalid/detail/episode.mp4",
        "https://source.invalid/detail/42.html?play=3&token=a%2Fb+keep",
    ];
    assert_eq!(episodes.len(), expected.len());
    for (index, expected) in expected.into_iter().enumerate() {
        assert_eq!(episodes[index]["url"], expected);
        assert_eq!(episodes[index]["index"], index);
    }
}

#[test]
fn detail_preserves_absolute_http_and_download_episode_urls() {
    let detail = detail(
        r#"<h1>Fixture</h1><div class="line">
        <a href="http://cdn.invalid/video.mp4?token=a%2Fb+keep">HTTP</a>
        <a href="https://cdn.invalid/video.m3u8">HTTPS</a>
        <a href="//cdn.invalid/video.m3u8">Network path</a>
        <a href="magnet:?xt=urn:btih:0123456789012345678901234567890123456789">Torrent</a>
        <a href="ed2k://|file|video.mp4|100|01234567890123456789012345678901|/">eD2k</a>
        <a href="thunder://QUFodHRwczovL2Nkbi5pbnZhbGlkL3ZpZGVvLm1wNFpa">Thunder</a>
        </div>"#,
    );
    let expected = [
        "http://cdn.invalid/video.mp4?token=a%2Fb+keep",
        "https://cdn.invalid/video.m3u8",
        "https://cdn.invalid/video.m3u8",
        "magnet:?xt=urn:btih:0123456789012345678901234567890123456789",
        "ed2k://|file|video.mp4|100|01234567890123456789012345678901|/",
        "thunder://QUFodHRwczovL2Nkbi5pbnZhbGlkL3ZpZGVvLm1wNFpa",
    ];
    for (index, expected) in expected.into_iter().enumerate() {
        assert_eq!(detail["lines"][0]["episodes"][index]["url"], expected);
    }
}

#[tokio::test]
async fn detail_non_http_episode_schemes_still_fail_media_resolution() {
    let folder = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(folder.path()).unwrap());
    let sources = Arc::new(Sources::new(store).unwrap());
    let media = Media::new(Arc::new(Catalogue::new(sources))).unwrap();
    for address in [
        "javascript:alert(1)",
        "data:video/mp4;base64,AAAA",
        "file:///C:/private.mp4",
        "blob:https://source.invalid/opaque",
    ] {
        let detail = detail(&format!(
            r#"<h1>Fixture</h1><div class="line"><a href="{address}">Episode</a></div>"#
        ));
        let resolved = detail["lines"][0]["episodes"][0]["url"].as_str().unwrap();
        assert_eq!(resolved, address);
        let result = media
            .resolve(resolved, &json!({}), &CancellationToken::new())
            .await;
        assert!(result.is_err(), "unsafe scheme became playable: {result:?}");
    }
}
