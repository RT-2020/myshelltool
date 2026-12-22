#[cfg(feature = "test-support")]
impl crate::Window {
    /// Return the painted bounds of the entire global search control.
    pub fn harness_combobox_bounds(&self, label: &str) -> Option<crate::Bounds<crate::Pixels>> {
        self.harness_control_bounds(label, accesskit::Role::ComboBox)
    }

    /// Return the painted bounds of a uniquely named button.
    pub fn harness_button_bounds(&self, label: &str) -> Option<crate::Bounds<crate::Pixels>> {
        self.harness_control_bounds(label, accesskit::Role::Button)
    }

    /// Locate a named button in the most recently painted test-window frame.
    pub fn harness_button_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::Button)
    }

    /// Locate a button by its accessible label and its element ID when labels are shared.
    #[cfg(debug_assertions)]
    pub fn harness_button_center_by_id(
        &self,
        label: &str,
        element_id: &'static str,
    ) -> Option<crate::Point<crate::Pixels>> {
        let debug = &self.a11y.debug;
        let element_id = format!("{:?}", crate::ElementId::from(element_id));
        let mut matches = debug
            .last_tree_update
            .as_ref()?
            .nodes
            .iter()
            .filter(|(id, node)| {
                node.role() == accesskit::Role::Button
                    && node.label() == Some(label)
                    && debug
                        .last_node_info
                        .get(id)
                        .and_then(|info| info.element_id.as_deref())
                        == Some(element_id.as_str())
            });
        let (id, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        self.a11y.node_bounds.get(id).map(|bounds| bounds.center())
    }

    /// Locate a menu item by its accessible name in the painted test frame.
    pub fn harness_menu_item_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::MenuItem)
    }

    /// Locate a named suggestion in the title bar search.
    pub fn harness_search_option_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::ListBoxOption)
    }

    /// Return the painted bounds of the title bar's suggestion panel.
    pub fn harness_search_suggestions_bounds(&self) -> Option<crate::Bounds<crate::Pixels>> {
        self.harness_control_bounds("搜索建议", accesskit::Role::ListBox)
    }

    /// Locate an ordinary named file list row in the painted test frame.
    pub fn harness_file_item_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::ListItem)
    }

    /// Locate a layout divider by its accessible name.
    pub fn harness_splitter_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::Splitter)
    }

    /// Locate a named content region, such as a monitoring chart.
    pub fn harness_region_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::Region)
    }

    /// Locate a named ordinary or protected input in the last test-window frame.
    pub fn harness_input_center(&self, label: &str) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_center(label, accesskit::Role::TextInput)
            .or_else(|| self.harness_control_center(label, accesskit::Role::PasswordInput))
    }

    fn harness_control_center(
        &self,
        label: &str,
        role: accesskit::Role,
    ) -> Option<crate::Point<crate::Pixels>> {
        self.harness_control_bounds(label, role)
            .map(|bounds| bounds.center())
    }

    fn harness_control_bounds(
        &self,
        label: &str,
        role: accesskit::Role,
    ) -> Option<crate::Bounds<crate::Pixels>> {
        let nodes = &self.a11y.debug.last_tree_update.as_ref()?.nodes;
        let mut matches = nodes
            .iter()
            .filter(|(_, node)| node.role() == role && node.label() == Some(label));
        let (id, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        self.a11y.node_bounds.get(id).copied()
    }
}
