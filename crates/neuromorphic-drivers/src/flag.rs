#[derive(Debug, Clone)]
pub struct Inner<IntoError, IntoWarning>
where
    IntoError: Clone + Send,
    IntoWarning: Clone + Send,
{
    pub error: Option<IntoError>,
    pub warning: Option<IntoWarning>,
}

#[derive(Debug, Clone)]
pub struct Flag<IntoError, IntoWarning>(
    std::sync::Arc<std::sync::Mutex<Inner<IntoError, IntoWarning>>>,
)
where
    IntoError: Clone + Send,
    IntoWarning: Clone + Send;

impl<IntoError, IntoWarning> Flag<IntoError, IntoWarning>
where
    IntoError: Clone + Send,
    IntoWarning: Clone + Send,
{
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Inner {
            error: None,
            warning: None,
        })))
    }

    pub fn store_error_if_not_set<Error>(&self, error: Error)
    where
        Error: Into<IntoError>,
    {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .error
            .get_or_insert(error.into());
    }

    pub fn store_warning_if_not_set<Warning>(&self, warning: Warning)
    where
        Warning: Into<IntoWarning>,
    {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .warning
            .get_or_insert(warning.into());
    }

    pub fn load_error(&self) -> Result<(), IntoError> {
        match self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .error
            .take()
        {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn load_warning(&self) -> Option<IntoWarning> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .warning
            .take()
    }
}

impl<IntoError, IntoWarning> Default for Flag<IntoError, IntoWarning>
where
    IntoError: Clone + Send,
    IntoWarning: Clone + Send,
{
    fn default() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Inner {
            error: None,
            warning: None,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestError(&'static str);

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestWarning;

    #[test]
    fn poisoned_flag_state_recovers_without_panicking() {
        let flag = Flag::<TestError, TestWarning>::new();
        let poisoned_inner = flag.0.clone();
        let poisoned = std::thread::spawn(move || {
            let _guard = poisoned_inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("poison flag state");
        })
        .join();
        assert!(poisoned.is_err());
        flag.store_error_if_not_set(TestError("driver"));
        flag.store_warning_if_not_set(TestWarning);
        assert_eq!(flag.load_error(), Err(TestError("driver")));
        assert_eq!(flag.load_warning(), Some(TestWarning));
    }
}
