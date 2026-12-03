fn main() {
    psboot::modules::autoload();
    psboot::run("psboot", psboot::builtin())
}
