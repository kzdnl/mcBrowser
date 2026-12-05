#[tokio::main]
async fn main() {
  std::process::exit(mcbrowser_sync::run().await);
}
