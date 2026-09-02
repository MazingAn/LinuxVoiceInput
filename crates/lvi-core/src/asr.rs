//! 定位：识别引擎的可替换端口（AsrProvider）与静态降级链。
//!
//! 功能：请求/结果/能力声明类型、健康预检、按链序自动降级。
//!
//! 设计原则：音频一律 16kHz mono f32，同步语义（调用方在专属线程使用）；
//! 能力经 ProviderDescriptor 协商而非硬依赖；某跳失败自动落下一跳，
//! 调用方无感知。端口对三类实现等价开放：进程内插件（当前）、sidecar
//! 子进程（类型已可序列化，迁移以消息为界）、HTTP 端点（远程 GPU 场景）。

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// 上下文提示：由上下文组装方产出，识别端按自身能力取用。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContextHint {
    /// 词表模式：嵌入式引擎经 hotwords 通道注入。
    pub hotwords: Vec<String>,
    /// 自然语言段落模式：仅支持 context/system 通道的引擎使用（如 HTTP 端点）。
    pub paragraph: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeRequest {
    /// 16kHz mono PCM。
    pub samples: Vec<f32>,
    pub context: Option<ContextHint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeResult {
    pub text: String,
    pub provider_id: String,
    pub elapsed: Duration,
}

/// 能力声明：路由与注入模式选择的依据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDescriptor {
    pub id: String,
    pub supports_hotwords: bool,
    pub supports_context_paragraph: bool,
}

#[derive(Debug)]
pub enum AsrError {
    /// 引擎不可用（模型缺失、加载失败、运行时错误）。
    ProviderUnavailable(String),
    /// 识别失败。
    TranscriptionFailed(String),
}

impl core::fmt::Display for AsrError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            AsrError::ProviderUnavailable(s) => write!(f, "provider unavailable: {s}"),
            AsrError::TranscriptionFailed(s) => write!(f, "transcription failed: {s}"),
        }
    }
}

pub trait AsrProvider {
    fn descriptor(&self) -> ProviderDescriptor;
    /// 录音前冒烟预检：验证引擎可运行（模型在、内存/显存可用）。
    fn health_check(&self) -> Result<(), AsrError>;
    fn transcribe(&self, req: &TranscribeRequest) -> Result<TranscribeResult, AsrError>;
}

/// 静态降级链：按链序尝试，单跳失败自动落到下一跳。
pub struct AsrRouter {
    chain: Vec<Box<dyn AsrProvider>>,
}

impl AsrRouter {
    pub fn new(chain: Vec<Box<dyn AsrProvider>>) -> Self {
        Self { chain }
    }

    /// 全链冒烟预检，返回 (provider_id, 结果)。启动时调用。
    pub fn preflight(&self) -> Vec<(String, Result<(), AsrError>)> {
        self.chain
            .iter()
            .map(|p| (p.descriptor().id.clone(), p.health_check()))
            .collect()
    }

    pub fn transcribe(&self, req: &TranscribeRequest) -> Result<TranscribeResult, AsrError> {
        let mut last: Option<AsrError> = None;
        for p in &self.chain {
            match p.transcribe(req) {
                Ok(r) => return Ok(r),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or(AsrError::ProviderUnavailable("fallback chain is empty".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        id: String,
        fail: bool,
        calls: RefCell<Vec<Vec<f32>>>,
    }
    impl Fake {
        fn ok(id: &str) -> Self {
            Self {
                id: id.into(),
                fail: false,
                calls: RefCell::new(vec![]),
            }
        }
        fn failing(id: &str) -> Self {
            Self {
                id: id.into(),
                fail: true,
                calls: RefCell::new(vec![]),
            }
        }
    }
    impl AsrProvider for Fake {
        fn descriptor(&self) -> ProviderDescriptor {
            ProviderDescriptor {
                id: self.id.clone(),
                supports_hotwords: true,
                supports_context_paragraph: false,
            }
        }
        fn health_check(&self) -> Result<(), AsrError> {
            if self.fail {
                Err(AsrError::ProviderUnavailable("fake".into()))
            } else {
                Ok(())
            }
        }
        fn transcribe(&self, req: &TranscribeRequest) -> Result<TranscribeResult, AsrError> {
            self.calls.borrow_mut().push(req.samples.clone());
            if self.fail {
                Err(AsrError::TranscriptionFailed("boom".into()))
            } else {
                Ok(TranscribeResult {
                    text: self.id.clone(),
                    provider_id: self.id.clone(),
                    elapsed: Duration::from_millis(1),
                })
            }
        }
    }

    #[test]
    fn fallback_chain_falls_to_next_on_failure() {
        let router = AsrRouter::new(vec![
            Box::new(Fake::failing("qwen3")),
            Box::new(Fake::ok("sensevoice")),
        ]);
        let req = TranscribeRequest {
            samples: vec![0.0; 16],
            context: None,
        };
        let r = router.transcribe(&req).expect("next hop should succeed");
        assert_eq!(r.provider_id, "sensevoice");
    }

    #[test]
    fn fallback_chain_all_failed_returns_last_error() {
        let router = AsrRouter::new(vec![Box::new(Fake::failing("a")), Box::new(Fake::failing("b"))]);
        let req = TranscribeRequest {
            samples: vec![],
            context: None,
        };
        assert!(router.transcribe(&req).is_err());
    }
}
