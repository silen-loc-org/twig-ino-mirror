use std::error::Error;

#[derive(Debug)]
pub struct ContextError {
    context: String,
    source: Box<dyn Error + Send + Sync>,
    suggestion: Option<String>,
}

impl ContextError {
    pub fn new<E>(context: impl Into<String>, source: E) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        Self {
            context: context.into(),
            source: Box::new(source),
            suggestion: None,
        }
    }

    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }

    fn suggestion(&self) -> Option<&str> {
        self.suggestion.as_deref()
    }
}

impl std::fmt::Display for ContextError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.context)
    }
}

impl Error for ContextError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.source.as_ref())
    }
}

pub fn format_cli_error(error: &(dyn Error + 'static)) -> String {
    let message = error.to_string();
    let mut lines = vec![format!("ino: {message}")];
    let mut previous = message;
    let mut source = error.source();
    while let Some(cause_error) = source {
        let cause = cause_error.to_string();
        if cause != previous {
            lines.push(format!("  Caused by: {cause}"));
        }
        previous = cause;
        source = cause_error.source();
    }

    let mut current = Some(error);
    while let Some(cause) = current {
        if let Some(context) = cause.downcast_ref::<ContextError>()
            && let Some(suggestion) = context.suggestion()
        {
            lines.push(format!("  Try: {suggestion}"));
            break;
        }
        current = cause.source();
    }

    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::{ContextError, format_cli_error};

    #[test]
    fn context_error_formats_context_cause_and_suggestion() {
        let error = ContextError::new(
            "starting self-update script `/tmp/missing.sh`",
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No such file or directory (os error 2)",
            ),
        )
        .with_suggestion("check that the script exists and is executable");

        let formatted = format_cli_error(&error);

        assert!(formatted.starts_with("ino: starting self-update script `/tmp/missing.sh`"));
        assert!(formatted.contains("Caused by: No such file or directory"));
        assert!(formatted.ends_with("Try: check that the script exists and is executable"));
    }

    #[test]
    fn context_error_exposes_its_source() {
        let error = ContextError::new(
            "opening a file",
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "No such file or directory (os error 2)",
            ),
        );

        assert_eq!(
            error
                .source()
                .and_then(|source| source.downcast_ref::<std::io::Error>())
                .map(std::io::Error::kind),
            Some(std::io::ErrorKind::NotFound)
        );
    }
}
