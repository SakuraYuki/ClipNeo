// Read-only check. No clipboard or history content is logged or stored.
use clipneo::sync::{
    api::{Account, Api},
    hub::Hub,
};
#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let api = Api::new(Account::load()?)?;
    let _hub = Hub::connect(&api)
        .await
        .map_err(|_| anyhow::anyhow!("SignalR connection failed"))?;
    println!("Protocol v2: {}", _hub.fast);
    let _current = api.current().await?;
    let _time = api.time().await?;
    let mut db = clipneo::history::History::memory()?;
    db.bind(&api.scope)?;
    let (mut active, mut deleted, mut invalid) = (0, 0, 0);
    for n in 1.. {
        let page = api.page(n, None).await?;
        if page.is_empty() {
            break;
        }
        db.merge(&page)?;
        for record in page {
            if record.is_deleted {
                deleted += 1;
            } else {
                active += 1;
                if record.profile.validate().is_err() {
                    invalid += 1;
                }
            }
        }
    }
    if let Some(formats) = api.formats().await? {
        db.replace_formats(&formats)?;
        println!("Rich text endpoint available, {} records", formats.len());
    }
    let searchable = db.snapshot()?.rows.len();
    println!(
        "SignalR connected, current profile verified. History: {active} active, {deleted} deleted, {invalid} invalid, {searchable} searchable in memory"
    );
    Ok(())
}
