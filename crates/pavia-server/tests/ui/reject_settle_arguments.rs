use pavia_server::__private::Settle;

struct Local;

impl Settle<Local, ()> for Result<(), ()> {
    fn into_result(self) -> Result<Local, ()> {
        self.map(|()| Local)
    }
}

fn main() {}
