use async_trait::async_trait;
use axum::body::Bytes;
use status_page::error::Result;
use status_page::public_snapshot::{Publication, SnapshotStorage};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;
use uuid::Uuid;

type Revision = (String, i64);

#[derive(Default)]
pub(super) struct Storage {
    manifests: Mutex<HashMap<Revision, Bytes>>,
    generations: Mutex<HashMap<(Revision, Uuid), Bytes>>,
}

fn revision(publication: &Publication) -> Revision {
    (publication.page_id().to_owned(), publication.revision())
}

#[async_trait]
impl SnapshotStorage for Storage {
    async fn manifest(&self, publication: &Publication) -> Result<Option<Bytes>> {
        Ok(self.manifests.lock().unwrap().get(&revision(publication)).cloned())
    }

    async fn generation_range(
        &self,
        publication: &Publication,
        generation: Uuid,
        bytes: Range<usize>,
    ) -> Result<Option<Bytes>> {
        Ok(self
            .generations
            .lock()
            .unwrap()
            .get(&(revision(publication), generation))
            .filter(|value| bytes.end <= value.len())
            .map(|value| value.slice(bytes)))
    }

    async fn stage_generation(&self, publication: &Publication, generation: Uuid, bytes: Bytes) -> Result<()> {
        self.generations
            .lock()
            .unwrap()
            .insert((revision(publication), generation), bytes);
        Ok(())
    }

    async fn commit_manifest(&self, publication: &Publication, bytes: Bytes) -> Result<()> {
        self.manifests.lock().unwrap().insert(revision(publication), bytes);
        Ok(())
    }
}
