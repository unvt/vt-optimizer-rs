pub use crate::counting::LayerAccum;
use crate::mbtiles::MbtilesStats;

#[derive(Debug, Clone, Copy)]
pub struct StatAccum {
    pub tile_count: u64,
    pub total_bytes: u64,
    pub max_bytes: u64,
}

impl StatAccum {
    pub fn add_tile(&mut self, length: u64) {
        self.tile_count += 1;
        self.total_bytes += length;
        self.max_bytes = self.max_bytes.max(length);
    }

    pub fn into_stats(self) -> MbtilesStats {
        let avg_bytes = self
            .total_bytes
            .checked_div(self.tile_count)
            .unwrap_or_default();
        MbtilesStats {
            tile_count: self.tile_count,
            total_bytes: self.total_bytes,
            max_bytes: self.max_bytes,
            avg_bytes,
        }
    }
}
