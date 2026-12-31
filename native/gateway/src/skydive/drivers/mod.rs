pub mod dashscope_omni;
pub mod grounding;
pub mod volc_realtime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Dashscope,
    Volcengine,
}

impl Provider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dashscope => "dashscope",
            Self::Volcengine => "volcengine",
        }
    }
}
