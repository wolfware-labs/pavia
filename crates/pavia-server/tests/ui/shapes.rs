use pavia_server::contract::Contract;
use pavia_server::methods::{HandlerContext, HandlerError, StatusError};
use pavia_server::proto::{error::ErrorStatus, registry::StatusCode};
use pavia_server::service::{Accepts, ServiceError, Services, Yields, client, service};

#[derive(Contract)]
#[pavia(open)]
enum State {
  Ready,
  #[pavia(catch_all)]
  Unknown(String),
}

impl ServiceError for State {
  fn into_status(self) -> StatusError<Self> {
    StatusError::new(ErrorStatus::try_from(StatusCode::NotFound).unwrap(), "missing").with_detail(self)
  }
}

mod exact {
  pub type Result<S, E> = std::result::Result<S, E>;
}

type Context = HandlerContext;
type Source = Accepts<State>;
type Sink = Yields<State>;
type Failure = HandlerError<State>;

#[service]
trait Feed {
  async fn show(&self, #[pavia(context)] ctx: Context, #[pavia(yields)] sink: Sink, state: State) -> exact::Result<(), Failure>;
  async fn collect(&self, #[pavia(accepts)] src: Source) -> ::std::result::Result<u64, HandlerError>;
  async fn reflect(&self, #[pavia(yields)] sink: Sink, #[pavia(accepts)] src: Source) -> Result<(), HandlerError<State>>;
  #[pavia(notify)]
  async fn changed(&self, #[pavia(context)] ctx: Context, state: State);
}

struct Live;

impl Feed for Live {
  async fn show(&self, _: Context, mut sink: Sink, state: State) -> Result<(), Failure> {
    sink.send(state).await?;
    Ok(())
  }

  async fn collect(&self, mut src: Source) -> Result<u64, HandlerError> {
    let mut count = 0;
    while src.next().await?.is_some() {
      count += 1;
    }
    Ok(count)
  }

  async fn reflect(&self, mut sink: Sink, mut src: Source) -> Result<(), Failure> {
    while let Some(state) = src.next().await? {
      sink.send(state).await?;
    }
    Ok(())
  }

  async fn changed(&self, _: Context, _: State) {}
}

#[client]
trait Peer {
  fn show(#[pavia(yields)] sink: Sink, state: State) -> exact::Result<(), String>;
  fn collect(#[pavia(accepts)] src: Source) -> u64;
  fn reflect(#[pavia(accepts)] src: Source, #[pavia(yields)] sink: Sink);
  #[pavia(notify)]
  fn changed(state: State);
}

fn main() {
  let mut services = Services::new();
  services.add(FeedService::new(Live)).unwrap().add(PeerClient).unwrap();
  pavia_server::manifest::render("app", &services).unwrap();
}
