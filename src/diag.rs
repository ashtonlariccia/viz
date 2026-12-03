#[derive(Clone, Copy)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

pub struct Diagnostic {
    pub severity: Severity,
    pub span: Span,
    pub message: String,
}

impl Diagnostic {
    pub fn error(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Error,
            span,
            message: message.into(),
        }
    }

    pub fn warning(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            span,
            message: message.into(),
        }
    }

    pub fn render(&self, path: &str, src: &str) -> String {
        let start = self.span.start;
        let line_start = src[..start].rfind('\n').map_or(0, |n| n + 1);
        let line_end = src[start..].find('\n').map_or(src.len(), |n| start + n);
        let line = src[..line_start].bytes().filter(|&b| b == b'\n').count() + 1;
        let col = start - line_start + 1;
        let text = &src[line_start..line_end];
        // Copy tabs so the caret lines up under the source line.
        let pad: String = text.as_bytes()[..col - 1]
            .iter()
            .map(|&b| if b == b'\t' { '\t' } else { ' ' })
            .collect();
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        format!(
            "{path}:{line}:{col}: {severity}: {}\n{text}\n{pad}^\n",
            self.message
        )
    }
}
