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
    /// Another place the message refers to, printed right after it as a `note:`.
    pub note: Option<(Span, String)>,
}

impl Diagnostic {
    pub fn error(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Error,
            span,
            message: message.into(),
            note: None,
        }
    }

    pub fn warning(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            span,
            message: message.into(),
            note: None,
        }
    }

    pub fn with_note(self, span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            note: Some((span, message.into())),
            ..self
        }
    }

    pub fn render(&self, path: &str, src: &str) -> String {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let mut text = render(path, src, self.span, severity, &self.message);
        if let Some((span, message)) = &self.note {
            text.push_str(&render(path, src, *span, "note", message));
        }
        text
    }
}

/// `path:line:col: severity: message`, then the source line, then a `^` under the column.
fn render(path: &str, src: &str, span: Span, severity: &str, message: &str) -> String {
    let start = span.start;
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
    format!("{path}:{line}:{col}: {severity}: {message}\n{text}\n{pad}^\n")
}
