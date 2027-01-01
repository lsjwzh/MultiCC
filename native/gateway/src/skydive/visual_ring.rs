use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct VisualFrame {
    pub pts_us: u64,
    pub jpeg: Vec<u8>,
    pub logical_size: [u32; 2],
}

#[derive(Debug, Clone)]
pub struct VisualRing {
    frames: VecDeque<VisualFrame>,
}

impl Default for VisualRing {
    fn default() -> Self {
        Self {
            frames: VecDeque::with_capacity(12),
        }
    }
}

impl VisualRing {
    pub fn push(&mut self, frame: VisualFrame) {
        if self.frames.len() == 12 {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }
    pub fn latest(&self) -> Option<&VisualFrame> {
        self.frames.back()
    }
    pub fn by_anchor(&self, viewed_pts_us: Option<u64>) -> Option<&VisualFrame> {
        match viewed_pts_us {
            Some(anchor) => self
                .frames
                .iter()
                .min_by_key(|frame| frame.pts_us.abs_diff(anchor)),
            None => self.latest(),
        }
    }
    pub fn len(&self) -> usize {
        self.frames.len()
    }
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }
}
