use std::sync::Arc;

use bytes::Bytes;
use futures_util::FutureExt;
use pavia_proto::data::{Codec, Value};
use pavia_proto::session_id::SessionId;

use crate::delivery::{Delivery, admit, enqueue};
use crate::methods::MethodName;
use crate::sessions::{GroupName, QUEUE, Queued, Recipient, Registry, Welcomed};
use crate::test_support::session_channel;

#[test]
fn debug_shows_the_client_declarations_and_codecs_but_not_the_registry() {
  let registry = Registry::new();
  let id = SessionId::parse("s_a").unwrap();
  let _registration = registry.register(
    Welcomed {
      id: id.clone(),
      user: None,
      codec: Codec::Cbor,
    },
    session_channel().0,
  );
  assert!(registry.add_to_group(&id, &GroupName::parse("secret").unwrap()).unwrap());
  let delivery = Delivery {
    registry,
    client: Arc::default(),
    codecs: vec![Codec::Cbor, Codec::Json],
  };
  assert_eq!(format!("{delivery:?}"), "Delivery { client: {}, codecs: [Cbor, Json], .. }");
}

#[tokio::test]
async fn enqueue_polls_healthy_recipients_with_the_full_queue_first_or_last() {
  let method = MethodName::parse("ui/progress").unwrap();
  let data = admit(&Value::Array(vec![Value::Null]), &[Codec::Cbor], &[Codec::Cbor], 0).unwrap();
  for full_first in [true, false] {
    let (full, full_inbox) = session_channel();
    for _ in 0..QUEUE {
      full.send_checked(method.as_str().to_owned(), Bytes::new()).await.unwrap();
    }
    let (left, mut left_inbox) = session_channel();
    let (right, mut right_inbox) = session_channel();
    let handles = if full_first {
      [full, left, right]
    } else {
      [left, right, full]
    };
    let recipients = handles
      .map(|handle| Recipient {
        handle,
        codec: Codec::Cbor,
      })
      .into();
    let mut send = std::pin::pin!(enqueue(recipients, &method, &data));
    assert!(send.as_mut().now_or_never().is_none());
    for inbox in [&mut left_inbox, &mut right_inbox] {
      assert_eq!(
        inbox.commands.try_recv().unwrap(),
        Queued::CheckedNotify {
          method: method.as_str().to_owned(),
          data: Bytes::from_static(&[0x81, 0xf6])
        }
      );
    }
    drop(full_inbox);
    assert!(send.now_or_never().is_some());
  }
}
