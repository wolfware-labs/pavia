use pavia_server::service::service;

#[service]
trait TooMany {
    fn one(&self);
    fn two(&self);
    fn three(&self);
    fn four(&self);
    fn five(&self);
    fn six(&self);
    fn seven(&self);
    fn eight(&self);
    fn nine(&self);
}

#[service]
trait Mixed {
    fn sync(&self);
    type Output;
}

fn main() {}
