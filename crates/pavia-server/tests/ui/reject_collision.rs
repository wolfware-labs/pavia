use pavia_server::service::{client, service};

struct ChatService;
#[service]
trait Chat { async fn ping(&self); }
struct PeerClient;
#[client]
trait Peer { fn pong(); }

fn main() {}
