//! `Render` impl for `lusid-plan::PlanNodeId`.

use crate::display_render;

use lusid_plan::PlanNodeId;

display_render!(PlanNodeId);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Render;
    use lusid_plan::PlanId;
    use std::path::PathBuf;

    #[test]
    fn display_matches_render() {
        let id = PlanNodeId::PlanItem {
            path: "nginx".parse().expect("the test's id is one"),
            plan_id: PlanId::Path(PathBuf::from("plan.lusid")),
        };
        assert_eq!(id.render().to_plain_string(), id.to_string());
    }
}
