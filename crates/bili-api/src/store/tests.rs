use std::cell::RefCell;

use super::*;
use crate::{LevelInfo, Secret, WbiImg};

#[derive(Default)]
struct Memory {
    data: RefCell<HashMap<String, Vec<u8>>>,
    fail_write: RefCell<Option<String>>,
}

impl Backend for Memory {
    async fn get<T: DeserializeOwned>(&self, kind: &str) -> Result<Option<T>> {
        self.data
            .borrow()
            .get(kind)
            .map(|bytes| decode(bytes))
            .transpose()
    }

    async fn put<T: Serialize>(&self, kind: &str, value: &T) -> Result<()> {
        if self.fail_write.borrow().as_deref() == Some(kind) {
            return Err(Error::Keyring("simulated write failure".into()));
        }
        self.data
            .borrow_mut()
            .insert(kind.to_owned(), encode(value)?);
        Ok(())
    }

    async fn remove(&self, kind: &str) -> Result<()> {
        self.data.borrow_mut().remove(kind);
        Ok(())
    }
}

fn example(mid: i64) -> (Session, NavInfo) {
    let session = Session::new(
        Secret::new(""),
        Secret::new(""),
        mid.to_string(),
        String::new(),
        None,
        Secret::new(""),
    );
    let nav = NavInfo {
        is_login: true,
        uname: format!("测试{mid}"),
        mid,
        face: String::new(),
        money: 0.0,
        level: LevelInfo {
            current_level: 0,
            current_exp: 0,
            next_exp: 0,
        },
        is_senior_member: false,
        wbi_img: WbiImg {
            img_url: String::new(),
            sub_url: String::new(),
        },
    };
    (session, nav)
}

#[tokio::test]
async fn migration_resumes_and_empty_selection_shadows_legacy() {
    let store = Store(Memory::default());
    let (a, nav) = example(1000);
    store.0.put(LEGACY, &a).await.unwrap();
    *store.0.fail_write.borrow_mut() = Some(INDEX.into());
    assert!(store.activate(&a, &nav, Login::Saved).await.is_err());
    assert!(store.0.data.borrow().contains_key(LEGACY));
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "1000");
    *store.0.fail_write.borrow_mut() = None;
    store.activate(&a, &nav, Login::Saved).await.unwrap();
    assert!(!store.0.data.borrow().contains_key(LEGACY));
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "1000");
    store.delete_account(nav.mid).await.unwrap();
    store.0.put(LEGACY, &a).await.unwrap();
    assert!(store.load().await.unwrap().is_none());
    assert!(store.load_account(nav.mid).await.unwrap().is_none());
}

#[tokio::test]
async fn keyring_timeout_returns_keyring_error() {
    let err = with_timeout(Duration::from_millis(10), async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(())
    })
    .await
    .expect_err("hung keyring operation must time out");
    assert!(matches!(err, Error::Keyring(msg) if msg.contains("timed out")));
}

#[tokio::test]
async fn accounts_are_independent_and_refresh_does_not_switch() {
    let store = Store(Memory::default());
    let (a, mut first) = example(1000);
    let (b, second) = example(2222);
    store.activate(&a, &first, Login::Qr).await.unwrap();
    first.uname.push('A');
    store.activate(&a, &first, Login::Qr).await.unwrap();
    store.activate(&b, &second, Login::Qr).await.unwrap();
    let entries = store.index().await.unwrap().unwrap().accounts;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].uname, first.uname);
    let rotated = Session::new(
        Secret::new(""),
        Secret::new(""),
        a.dede_user_id().to_owned(),
        String::new(),
        None,
        Secret::new("rotated"),
    );
    store.save(&a, &rotated).await.unwrap();
    assert!(store.activate(&a, &first, Login::Saved).await.is_err());
    assert!(store.save(&a, &a).await.is_err());
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "2222");
    store
        .activate(&rotated, &first, Login::Saved)
        .await
        .unwrap();
    store.delete_account(first.mid).await.unwrap();
    assert!(store.load().await.unwrap().is_none());
    assert!(store.save(&rotated, &rotated).await.is_err());
    assert!(store.load_account(first.mid).await.unwrap().is_none());
    assert_eq!(
        store
            .load_account(second.mid)
            .await
            .unwrap()
            .unwrap()
            .dede_user_id(),
        "2222"
    );
    store.activate(&b, &second, Login::Saved).await.unwrap();
    store.delete_account(first.mid).await.unwrap();
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "2222");
}

#[tokio::test]
async fn mismatches_and_storage_failure_keep_current_account() {
    let store = Store(Memory::default());
    let (a, first) = example(1000);
    let (b, second) = example(2222);
    store.activate(&a, &first, Login::Qr).await.unwrap();
    assert!(store.activate(&a, &second, Login::Qr).await.is_err());
    assert!(store.save(&a, &b).await.is_err());
    *store.0.fail_write.borrow_mut() = Some(INDEX.into());
    assert!(store.activate(&b, &second, Login::Qr).await.is_err());
    assert!(store.load_account(second.mid).await.unwrap().is_none());
    assert!(store.delete_account(first.mid).await.is_err());
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "1000");
    assert_eq!(store.index().await.unwrap().unwrap().accounts.len(), 1);
}

#[tokio::test]
#[ignore = "needs Secret Service"]
async fn session_store_keyring_roundtrip() {
    let store = Store(Keyring::open("bilinux-test").await.unwrap());
    let (session, nav) = example(1000);
    store.activate(&session, &nav, Login::Qr).await.unwrap();
    let loaded = store.load().await.unwrap().unwrap();
    store.delete_account(nav.mid).await.unwrap();
    let gone = store.load().await.unwrap();
    store.0.remove(INDEX).await.unwrap();
    assert_eq!(loaded.dede_user_id(), "1000");
    assert!(gone.is_none());
}

#[tokio::test]
async fn first_qr_preserves_a_different_legacy_account() {
    let store = Store(Memory::default());
    let (a, first) = example(1000);
    let (b, second) = example(2222);
    store.0.put(LEGACY, &a).await.unwrap();
    *store.0.fail_write.borrow_mut() = Some(INDEX.into());
    assert!(store.activate(&b, &second, Login::Qr).await.is_err());
    assert_eq!(store.0.data.borrow().len(), 1);
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "1000");
    *store.0.fail_write.borrow_mut() = None;
    store.activate(&b, &second, Login::Qr).await.unwrap();
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "2222");
    assert!(!store.0.data.borrow().contains_key(LEGACY));
    let index = store.index().await.unwrap().unwrap();
    assert!(index.contains(first.mid));
    assert!(index.contains(second.mid));
    store.activate(&a, &first, Login::Saved).await.unwrap();
    assert_eq!(store.load().await.unwrap().unwrap().dede_user_id(), "1000");
}

#[test]
fn malformed_secret_never_echoes_input() {
    let error = decode::<Session>(br#"{"sid":42,"sessdata":"invalid"}"#).unwrap_err();
    assert_eq!(error.to_string(), "keyring error: invalid account record");
}
