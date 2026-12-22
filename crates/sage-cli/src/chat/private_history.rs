//! Suppress sensitive lines before Reedline can recall or persist them.
use reedline::{
    FileBackedHistory, History, HistoryItem, HistoryItemId, HistorySessionId, Result, SearchQuery,
};

pub(super) struct PrivateHistory(pub(super) FileBackedHistory);

impl History for PrivateHistory {
    fn save(&mut self, mut item: HistoryItem) -> Result<HistoryItem> {
        if super::names_a_key(&item.command_line) {
            item.command_line.clear();
            item.id = None;
            return Ok(item);
        }
        self.0.save(item)
    }
    fn load(&self, id: HistoryItemId) -> Result<HistoryItem> {
        self.0.load(id)
    }
    fn count(&self, q: SearchQuery) -> Result<i64> {
        self.0.count(q)
    }
    fn search(&self, q: SearchQuery) -> Result<Vec<HistoryItem>> {
        self.0.search(q)
    }
    fn update(&mut self, id: HistoryItemId, f: &dyn Fn(HistoryItem) -> HistoryItem) -> Result<()> {
        self.0.update(id, f)
    }
    fn clear(&mut self) -> Result<()> {
        self.0.clear()
    }
    fn delete(&mut self, id: HistoryItemId) -> Result<()> {
        self.0.delete(id)
    }
    fn sync(&mut self) -> std::io::Result<()> {
        self.0.sync()
    }
    fn session(&self) -> Option<HistorySessionId> {
        self.0.session()
    }
}
