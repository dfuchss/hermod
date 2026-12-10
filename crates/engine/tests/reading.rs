//! The reader's remembered HTML choice through the engine: per sender, per domain and for all
//! mail, the narrowest one winning.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{Engine, EngineSettings, Error};
use hermod_protocol::{HtmlPreference, HtmlScope};
use tempfile::TempDir;

#[tokio::test]
async fn the_html_choice_is_remembered_per_sender_domain_and_for_all_mail() {
    let directory = TempDir::new().expect("temp dir");
    let engine = Engine::open(
        directory.path(),
        Vec::new(),
        FakeConnector(FakeServer::new(CONDSTORE_MOVE_UIDPLUS)),
        EngineSettings::default(),
    )
    .expect("open engine");
    let preference = |sender: &'static str| {
        let engine = &engine;
        async move { engine.html_preference(sender).await.expect("preference") }
    };
    assert_eq!(
        preference("ann@news.example").await,
        HtmlPreference::default()
    );

    let set = |sender: &'static str, scope, show| {
        let engine = &engine;
        async move {
            engine
                .set_html_preference(sender, scope, show)
                .await
                .expect("set preference");
        }
    };
    set("Ann@News.example", HtmlScope::Sender, Some(true)).await;
    set("bob@news.example", HtmlScope::Domain, Some(false)).await;
    let ann = preference("ann@news.example").await;
    assert_eq!(
        ann,
        HtmlPreference {
            sender: Some(true),
            domain: Some(false),
            all: None,
        }
    );
    assert!(ann.show_html());
    // Another sender of the domain gets the domain's choice, one elsewhere the default.
    assert!(!preference("carol@news.example").await.show_html());
    set("carol@news.example", HtmlScope::All, Some(true)).await;
    assert!(!preference("carol@news.example").await.show_html());
    assert!(preference("dave@elsewhere.example").await.show_html());
    set("ann@news.example", HtmlScope::Sender, None).await;
    assert!(!preference("ann@news.example").await.show_html());

    assert!(matches!(
        engine
            .set_html_preference("no address", HtmlScope::Sender, Some(true))
            .await,
        Err(Error::InvalidAddress(_))
    ));
    engine.shutdown().await;
}
