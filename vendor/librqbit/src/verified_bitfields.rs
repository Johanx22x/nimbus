// Added by the Nimbus contributors (LOCAL-PATCH.md): not in upstream.
//
// The host application's own record of the pieces it holds. Upstream
// reads a fast-resume bitfield only from its session persistence store,
// which also re-adds every torrent it lists on start; the host keeps its
// own state and wants neither. With `SessionOptions::verified_bitfields`
// set, the initial check asks it instead: a bitfield it returns goes
// through upstream's usual fast-resume validation (its length, then a
// sample of the pieces it claims read back and hashed), and a torrent it
// has none for is checked in full, as without fast resume. Nothing is
// written by librqbit: the result of a full check stays in memory.

use crate::{
    api::TorrentIdOrHash,
    bitv::BitV,
    bitv_factory::BitVFactory,
    type_aliases::BF,
};
use librqbit_core::Id20;
use std::sync::Arc;

/// Where verified piece bitfields come from.
pub trait VerifiedBitfields: Send + Sync {
    /// The bitfield of the pieces of `info_hash` known to be on disk and
    /// verified, one bit per piece, most significant bit first, as the
    /// BitTorrent `bitfield` message lays it out; `None` for a full check.
    /// Asked once per initial check.
    fn take(&self, info_hash: Id20) -> Option<Vec<u8>>;
}

pub(crate) struct VerifiedBitVFactory(pub(crate) Arc<dyn VerifiedBitfields>);

#[async_trait::async_trait]
impl BitVFactory for VerifiedBitVFactory {
    async fn load(&self, id: TorrentIdOrHash) -> anyhow::Result<Option<Box<dyn BitV>>> {
        // The initial check asks by info hash; anything else gets nothing.
        let TorrentIdOrHash::Hash(hash) = id else {
            return Ok(None);
        };
        Ok(self
            .0
            .take(hash)
            .map(|bytes| BF::from_boxed_slice(bytes.into_boxed_slice()).into_dyn()))
    }

    async fn clear(&self, _id: TorrentIdOrHash) -> anyhow::Result<()> {
        Ok(())
    }

    async fn store_initial_check(
        &self,
        _id: TorrentIdOrHash,
        b: BF,
    ) -> anyhow::Result<Box<dyn BitV>> {
        Ok(Box::new(b))
    }
}
