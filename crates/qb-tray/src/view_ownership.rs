//! Private view policy; no I/O or window calls.
#[derive(Default)]
pub(super) struct ViewOwnership {
    owner: usize,
    value: Option<String>,
}
impl std::ops::Deref for ViewOwnership {
    type Target = Option<String>;
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}
impl ViewOwnership {
    pub(super) fn owner(&self) -> usize {
        self.owner
    }
    // Every UI transition (even to the same text) invalidates earlier work.
    pub(super) fn set(&mut self, value: Option<String>) -> usize {
        self.owner = self.owner.checked_add(1).expect("view owner exhausted");
        self.value = value;
        self.owner
    }
    pub(super) fn publish(&mut self, owner: usize, value: Option<String>) -> bool {
        if self.owner != owner {
            return false;
        }
        self.value = value;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_new_view_invalidates_work_started_for_the_old_one() {
        let mut view = ViewOwnership::default();
        let a = view.set(Some("menu:A".into()));
        assert!(view.publish(a, Some("menu:A:completed".into())));
        // The same text is a new view, too.
        let again = view.set(view.clone());
        assert!(!view.publish(a, None));
        assert_eq!(view.as_deref(), Some("menu:A:completed"));
        let b = view.set(Some("menu:B".into()));
        assert!(!view.publish(again, None));
        assert_eq!((view.owner(), view.as_deref()), (b, Some("menu:B")));
        assert!(view.publish(b, None));
        assert!(view.is_none());
    }
}
