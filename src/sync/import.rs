use super::*;
use crate::organizer::Mark;
use clipneo_core::import::{Item, Plan};

// Run on the import worker. The sync runtime continues receiving live copies.
pub fn apply(plan: Plan, store: Store, client: Option<Client>) -> Result<usize> {
    let mut added = 0;
    for i in 0..plan.rows.len() {
        let item = plan.item(i)?;
        let inserted = if let Some(c) = &client {
            c.runtime.block_on(c.state.import_item(item))?
        } else {
            store.lock().unwrap().import_local(item)?
        };
        added += usize::from(inserted);
    }
    if let Some(c) = client {
        c.state.dirty();
    }
    Ok(added)
}
impl State {
    async fn import_item(&self, item: Item) -> Result<bool> {
        let key = item.profile.id();
        let (record, rich) = if self.fast.load(SeqCst) {
            let commit = item.commit();
            self.api.send_blocks(&commit, item.bytes.as_deref()).await?;
            let receipt = self.api.commit(&commit).await?;
            if !receipt.inserted {
                return Ok(false);
            }
            (receipt.record, receipt.rich)
        } else {
            let (mut record, inserted) = self
                .api
                .save_history(&item.profile, item.bytes, item.when, false)
                .await?;
            if !inserted {
                return Ok(false);
            }
            let rich = item.rich.is_some();
            if rich {
                self.api.set_format(&item.profile, item.rich).await?;
            }
            if item.meta.pinned {
                record = self.api.set_mark(&key, Mark::Pin(true)).await?;
            }
            if item.meta.starred {
                record = self.api.set_mark(&key, Mark::Star(true)).await?;
            }
            if let Some(group) = item.meta.group {
                let mut groups = self.api.organizer().await?.context("该服务器不支持分组")?;
                if !groups.groups.contains(&group) {
                    groups.groups.push(group.clone());
                }
                groups.members.insert(key.clone(), group);
                let saved = self.api.save_organizer(&groups).await?;
                self.store.lock().unwrap().update_organizer(&saved)?;
            }
            (record, rich)
        };
        let mut store = self.store.lock().unwrap();
        store.merge(&[record])?;
        store.set_format(&key, rich)?;
        Ok(true)
    }
}
