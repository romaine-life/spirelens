//! `spirelens-db.exe`: the program on its own, as the SpireLens mod and home-sync know it.

fn main() {
    std::process::exit(spirelens_db::run(std::env::args_os().skip(1).collect()))
}
