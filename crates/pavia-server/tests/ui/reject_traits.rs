use pavia_server::service::{client, service};

#[service]
trait Generic<T> { async fn run(&self); }
#[service]
trait Bounds: Send { async fn run(&self); }
#[client]
trait Where where Self: Sized { fn run(); }
#[client]
trait Item { type Output; }
#[service]
unsafe trait Unsafe { async fn run(&self); }
#[client(rename = "bad-name")]
trait Bad {}
#[service]
trait Café {}
#[client(rename = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx")]
trait Long {}
#[service(rename = "one", rename = "two")]
trait Twice {}
#[client(crate = "here", crate = "there")]
trait DuplicateCrate {}
#[service(auth = "admin")]
trait Policy {}
#[service]
#[allow(dead_code)]
trait Attr {}
#[service]
trait Duplicate {
    async fn one(&self);
    #[pavia(rename = "one")]
    async fn two(&self);
}

fn main() {}
