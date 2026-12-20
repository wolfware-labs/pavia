use pavia_server::service::service;

#[service]
trait Chat { async fn wait(&self); }

struct State;

impl Chat for State {
    async fn wait(&self) {
        let local = std::rc::Rc::new(1);
        std::future::ready(()).await;
        drop(local);
    }
}

fn main() {}
