use crayon_core::cache::Cache;
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn abandoning_last_waiter_releases_request_and_allows_retry() {
    let cache = Cache::default();
    let resource = Arc::new(());
    let released = Arc::downgrade(&resource);
    let mut request = Box::pin(cache.coalesce("request".into(), async move {
        let _resource = resource;
        std::future::pending().await
    }));
    assert!(futures_util::poll!(&mut request).is_pending());
    drop(request);
    assert!(
        released.upgrade().is_none(),
        "最后一个等待者退出时必须释放旧请求"
    );
    assert_eq!(
        cache
            .coalesce("request".into(), async { Ok(json!("fresh")) })
            .await
            .unwrap(),
        json!("fresh")
    );
}

#[tokio::test]
async fn abandoning_one_waiter_keeps_other_callers_on_same_request() {
    let cache = Cache::default();
    let (send, receive) = tokio::sync::oneshot::channel();
    let mut first =
        Box::pin(cache.coalesce("request".into(), async move { Ok(receive.await.unwrap()) }));
    assert!(futures_util::poll!(&mut first).is_pending());
    let mut second = Box::pin(cache.coalesce("request".into(), async {
        panic!("不能重复请求");
    }));
    assert!(futures_util::poll!(&mut second).is_pending());
    drop(first);
    let mut third = Box::pin(cache.coalesce("request".into(), async {
        panic!("仍有等待者时必须合并");
    }));
    assert!(futures_util::poll!(&mut third).is_pending());
    send.send(json!("shared")).unwrap();
    assert_eq!(second.await.unwrap(), json!("shared"));
    assert_eq!(third.await.unwrap(), json!("shared"));
    assert_eq!(
        cache
            .coalesce("request".into(), async { Ok(json!("next")) })
            .await
            .unwrap(),
        json!("next")
    );
}

#[tokio::test]
async fn abandoning_nested_requests_releases_both_layers() {
    let cache = Arc::new(Cache::default());
    let inner_cache = cache.clone();
    let resource = Arc::new(());
    let released = Arc::downgrade(&resource);
    let mut request = Box::pin(cache.coalesce("section".into(), async move {
        inner_cache
            .coalesce("http".into(), async move {
                let _resource = resource;
                std::future::pending().await
            })
            .await
    }));
    assert!(futures_util::poll!(&mut request).is_pending());
    drop(request);
    assert!(released.upgrade().is_none());
    assert_eq!(Arc::strong_count(&cache), 1);
}

#[test]
fn capacity_evicts_oldest_insertion_and_replacement_refreshes_it() {
    let cache = Cache::default();
    let ttl = Duration::from_secs(60);
    cache.insert("a".into(), json!(1), ttl, 2);
    cache.insert("b".into(), json!(2), ttl, 2);
    cache.insert("a".into(), json!(3), ttl, 2);
    cache.insert("c".into(), json!(4), ttl, 2);
    assert_eq!(cache.read("a"), Some(json!(3)));
    assert_eq!(cache.read("b"), None);
    assert_eq!(cache.read("c"), Some(json!(4)));
}

#[test]
fn expired_entries_and_zero_capacity_are_never_returned() {
    let cache = Cache::default();
    cache.insert("expired".into(), json!(1), Duration::ZERO, 2);
    cache.insert("fresh".into(), json!(2), Duration::from_secs(60), 2);
    assert_eq!(cache.read("expired"), None);
    assert_eq!(cache.read("fresh"), Some(json!(2)));
    cache.insert("none".into(), json!(3), Duration::from_secs(60), 0);
    assert_eq!(cache.read("none"), None);
    assert_eq!(cache.read("fresh"), None);
}

#[tokio::test]
async fn clear_separates_new_requests_from_older_shared_work() {
    let cache = Cache::default();
    let (send_old, receive_old) = tokio::sync::oneshot::channel();
    let mut old =
        Box::pin(cache.coalesce(
            "request".into(),
            async move { Ok(receive_old.await.unwrap()) },
        ));
    assert!(futures_util::poll!(&mut old).is_pending());
    cache.clear();
    let mut fresh = Box::pin(cache.coalesce("request".into(), async { Ok(json!("fresh")) }));
    assert!(
        matches!(futures_util::poll!(&mut fresh), std::task::Poll::Ready(Ok(value)) if value == json!("fresh"))
    );
    send_old.send(json!("old")).unwrap();
    assert_eq!(old.await.unwrap(), json!("old"));
}

#[test]
fn reading_an_entry_does_not_change_fifo_eviction_order() {
    let cache = Cache::default();
    let ttl = Duration::from_secs(60);
    cache.insert("old".into(), json!(1), ttl, 2);
    cache.insert("new".into(), json!(2), ttl, 2);
    assert_eq!(cache.read("old"), Some(json!(1)));
    cache.insert("third".into(), json!(3), ttl, 2);
    assert!(cache.read("old").is_none());
}

#[test]
fn byte_budget_counts_utf8_keys_and_json_and_releases_replacements() {
    let cache = Cache::with_byte_capacity(12);
    let ttl = Duration::from_secs(60);
    // Key + serialized JSON = 3 + 5 UTF-8 bytes, not character count.
    cache.insert("键".into(), json!("值"), ttl, 10);
    assert_eq!(cache.bytes(), 8);
    cache.insert("b".into(), json!(12), ttl, 10);
    assert_eq!(cache.bytes(), 11);
    cache.insert("c".into(), json!(12), ttl, 10);
    assert!(cache.read("键").is_none());
    assert_eq!(cache.bytes(), 6);
    cache.insert("b".into(), json!(1), ttl, 10);
    assert_eq!(cache.bytes(), 5);
    cache.insert("huge".into(), json!("01234567890123456789"), ttl, 10);
    assert!(cache.read("huge").is_none());
    assert_eq!(
        cache.bytes(),
        5,
        "oversized entries must not evict useful entries"
    );
    cache.insert("b".into(), json!(1), Duration::ZERO, 10);
    assert!(cache.read("b").is_none());
    assert_eq!(cache.bytes(), 3);
    cache.clear();
    assert_eq!(cache.bytes(), 0);
}

#[test]
fn an_old_generation_cannot_refill_cleared_entries() {
    let cache = Cache::default();
    let generation = cache.generation();
    cache.clear();
    assert!(!cache.insert_if_generation(
        generation,
        "old".into(),
        json!(1),
        Duration::from_secs(60),
        2
    ));
    assert!(cache.read("old").is_none());
    assert!(cache.insert_if_generation(
        cache.generation(),
        "new".into(),
        json!(2),
        Duration::from_secs(60),
        2
    ));
    assert_eq!(cache.read("new"), Some(json!(2)));
}

#[tokio::test]
async fn canceling_one_subscriber_preserves_the_other_subscriber() {
    let cache = Cache::default();
    let cancel = tokio_util::sync::CancellationToken::new();
    let keep = tokio_util::sync::CancellationToken::new();
    let (send, receive) = tokio::sync::oneshot::channel();
    let resource = Arc::new(());
    let released = Arc::downgrade(&resource);
    let mut first = Box::pin(cache.coalesce_cancellable(
        "request".into(),
        async move {
            let _resource = resource;
            Ok(receive.await.unwrap())
        },
        &cancel,
    ));
    assert!(futures_util::poll!(&mut first).is_pending());
    let mut second = Box::pin(cache.coalesce_cancellable(
        "request".into(),
        async { panic!("must share") },
        &keep,
    ));
    assert!(futures_util::poll!(&mut second).is_pending());
    cancel.cancel();
    assert!(first.await.unwrap_err().to_string().contains("取消"));
    assert!(released.upgrade().is_some());
    send.send(json!("shared")).unwrap();
    assert_eq!(second.await.unwrap(), json!("shared"));
    assert!(released.upgrade().is_none());
}

#[tokio::test]
async fn canceling_the_last_subscriber_releases_work_without_polling_new_work() {
    let cache = Cache::default();
    let cancel = tokio_util::sync::CancellationToken::new();
    let resource = Arc::new(());
    let released = Arc::downgrade(&resource);
    let mut request = Box::pin(cache.coalesce_cancellable(
        "request".into(),
        async move {
            let _resource = resource;
            std::future::pending().await
        },
        &cancel,
    ));
    assert!(futures_util::poll!(&mut request).is_pending());
    cancel.cancel();
    assert!(request.await.unwrap_err().to_string().contains("取消"));
    assert!(released.upgrade().is_none());
    assert!(
        cache
            .coalesce_cancellable(
                "request".into(),
                async { panic!("already canceled") },
                &cancel
            )
            .await
            .is_err()
    );
    assert_eq!(
        cache
            .coalesce("request".into(), async { Ok(json!("retry")) })
            .await
            .unwrap(),
        json!("retry")
    );
}
