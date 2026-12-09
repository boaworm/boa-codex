//! boa-codex: the popups of `/skills-claude`. See `crate::claude_skills`.

use std::path::PathBuf;

use codex_protocol::cwd_confinement;
use codex_utils_absolute_path::AbsolutePathBuf;

use super::ChatWidget;
use crate::app_event::AppEvent;
use crate::bottom_pane::SelectionItem;
use crate::bottom_pane::SelectionViewParams;
use crate::bottom_pane::popup_consts::standard_popup_hint_line;
use crate::claude_skills;

impl ChatWidget {
    fn local_cwd(&self) -> Option<PathBuf> {
        self.current_cwd
            .to_abs_path()
            .ok()
            .map(AbsolutePathBuf::into_path_buf)
    }

    /// The question first: nothing under `.claude` is read before the user says yes.
    pub(crate) fn open_claude_skills_question(&mut self) {
        let roots = claude_skills::skill_roots(dirs::home_dir().as_deref(), self.local_cwd().as_deref());
        let places = roots
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(" and ");
        let items = vec![
            SelectionItem {
                name: "Yes, list them".to_string(),
                description: Some(
                    "Codex reads the folders to show the list. A skill you pick gets read \
                     access to its own folder for this session."
                        .to_string(),
                ),
                actions: vec![Box::new(|tx| {
                    tx.send(AppEvent::OpenClaudeSkillsList);
                })],
                dismiss_on_select: true,
                ..Default::default()
            },
            SelectionItem {
                name: "No".to_string(),
                description: Some("Nothing is read.".to_string()),
                dismiss_on_select: true,
                ..Default::default()
            },
        ];
        self.bottom_pane.show_selection_view(SelectionViewParams {
            title: Some("Claude skills".to_string()),
            subtitle: Some(format!("Read {places}?")),
            footer_hint: Some(standard_popup_hint_line()),
            items,
            ..SelectionViewParams::picker()
        });
    }

    pub(crate) fn open_claude_skills_list(&mut self) {
        let roots = claude_skills::skill_roots(dirs::home_dir().as_deref(), self.local_cwd().as_deref());
        let skills = claude_skills::scan(&roots);
        if skills.is_empty() {
            self.add_info_message(
                "No Claude skills found.".to_string(),
                Some(
                    roots
                        .iter()
                        .map(|root| root.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
            );
            return;
        }
        let items = skills
            .into_iter()
            .map(|skill| {
                let name = skill.name.clone();
                let description = skill.description.clone();
                SelectionItem {
                    name,
                    description: (!description.is_empty()).then_some(description),
                    actions: vec![Box::new(move |tx| {
                        tx.send(AppEvent::UseClaudeSkill {
                            name: skill.name.clone(),
                            description: skill.description.clone(),
                            dir: skill.dir.clone(),
                        });
                    })],
                    dismiss_on_select: true,
                    ..Default::default()
                }
            })
            .collect();
        self.bottom_pane.show_selection_view(SelectionViewParams {
            title: Some("Claude skills".to_string()),
            subtitle: Some("Pick one; it is put in the message box for you to finish".to_string()),
            footer_hint: Some(standard_popup_hint_line()),
            items,
            is_searchable: true,
            ..SelectionViewParams::picker()
        });
    }

    /// Makes the skill's folder readable for the rest of the session (from the next turn)
    /// and puts the instruction in the composer. The message is not sent: the user adds the
    /// task and sends it.
    pub(crate) fn use_claude_skill(&mut self, name: String, description: String, dir: PathBuf) {
        let skill = claude_skills::ClaudeSkill {
            name,
            description,
            dir,
        };
        if cwd_confinement::active().is_some() {
            match AbsolutePathBuf::from_absolute_path(&skill.dir) {
                Ok(dir) => cwd_confinement::add_startup_grants(vec![cwd_confinement::read_grant(dir)]),
                Err(err) => {
                    self.add_error_message(format!(
                        "Cannot give read access to {}: {err}",
                        skill.dir.display()
                    ));
                    return;
                }
            }
            self.add_info_message(
                format!("{} can be read for the rest of this session.", skill.dir.display()),
                /*hint*/ None,
            );
        }
        self.insert_str(&claude_skills::composer_text(&skill));
    }
}
