use crate::parser::ParseError;
use crate::store::node::{Attribute, NodeId, NodeKind};
use crate::store::strings::StringId;
use crate::store::Store;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttDiagnosticKind {
    UnmatchedGroup,
    MalformedAttribute,
    AttributeOutsideGroup,
    UnrecognizedLine,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttDiagnostic {
    pub line: usize,
    pub kind: AttDiagnosticKind,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttParseReport {
    pub matched_groups: usize,
    pub unmatched_groups: usize,
    pub attributes_attached: usize,
    pub diagnostics: Vec<AttDiagnostic>,
}

/// Backwards-compatible ATT entry point. Use parse_att_with_report when callers
/// need to inspect skipped or unmatched records.
pub fn parse_att(input: &str, store: &mut Store) -> Result<(), ParseError> {
    parse_att_with_report(input, store).map(|_| ())
}

pub fn parse_att_with_report(input: &str, store: &mut Store) -> Result<AttParseReport, ParseError> {
    let mut report = AttParseReport::default();
    let mut lines = input.lines().enumerate().peekable();
    let mut start_separator = "NEW".to_string();
    let mut end_separator = "END".to_string();
    let mut name_separator = ":=".to_string();
    let mut value_separator = "&end&".to_string();

    if let Some((_, first)) = lines.peek().copied() {
        if first.trim_start_matches('\u{feff}').starts_with("CADC_Attributes_File") {
            let (_, header) = lines.next().unwrap_or((0, ""));
            for field in header.split(',').skip(1) {
                let field = field.trim();
                if let Some((key, value)) = field.split_once(':') {
                    let key = key.trim().to_ascii_lowercase();
                    let value = value.trim();
                    match key.as_str() {
                        "start_separator" => start_separator = value.to_string(),
                        "end_separator" => end_separator = value.to_string(),
                        "name_end" => {
                            name_separator = if value.starts_with(":=") { ":=".to_string() } else { value.to_string() };
                        }
                        "sep" | "separator" => value_separator = value.to_string(),
                        _ => {}
                    }
                }
            }

            let header_marker = format!("{start_separator} Header Information");
            if lines.peek().is_some_and(|(_, line)| line.trim().starts_with(&header_marker)) {
                lines.next();
                for (line_number, line) in lines.by_ref() {
                    let trimmed = line.trim();
                    if trimmed == end_separator || trimmed.ends_with(&end_separator) {
                        break;
                    }
                    let attribute_separator = if trimmed.contains(&name_separator) {
                        name_separator.as_str()
                    } else {
                        "="
                    };
                    let parsed = parse_attribute_line(trimmed, attribute_separator, &value_separator)?;
                    let malformed_parts: Vec<&str> = trimmed
                        .split(&value_separator)
                        .map(str::trim)
                        .filter(|part| !part.is_empty() && !part.contains(attribute_separator))
                        .collect();
                    if !malformed_parts.is_empty() || (parsed.is_empty() && !trimmed.is_empty()) {
                        report.diagnostics.push(AttDiagnostic {
                            line: line_number + 1,
                            kind: AttDiagnosticKind::MalformedAttribute,
                            text: trimmed.to_string(),
                        });
                    }
                    for (key, value) in parsed {
                        store.push_att_header_attribute(key, value);
                    }
                }
            }
        }
    }

    // None is an explicit unmatched-group barrier. Attributes and descendants
    // beneath it cannot accidentally attach to the nearest matched ancestor.
    let mut node_stack: Vec<(usize, Option<NodeId>)> = Vec::new();
    let mut used_nodes: HashSet<NodeId> = HashSet::new();

    for (line_number, line) in lines {
        if line.trim().is_empty() {
            continue;
        }

        let indent = count_indentation(line);
        let trimmed = line.trim();

        if let Some(name_part) = trimmed.strip_prefix(&start_separator) {
            let name = name_part.trim().trim_matches(|c| c == '\'' || c == '"');
            while let Some(&(parent_indent, _)) = node_stack.last() {
                if parent_indent < indent {
                    break;
                }
                node_stack.pop();
            }

            let blocked_by_unmatched_parent = node_stack.last().is_some_and(|(_, id)| id.is_none());
            let target = if blocked_by_unmatched_parent {
                None
            } else if let Some((_, Some(parent_id))) = node_stack.last() {
                find_child_group_by_name(store, *parent_id, name, &used_nodes)
            } else {
                find_root_group_by_name(store, name, &used_nodes)
            };

            if let Some(node_id) = target {
                used_nodes.insert(node_id);
                report.matched_groups += 1;
                node_stack.push((indent, Some(node_id)));
            } else {
                report.unmatched_groups += 1;
                report.diagnostics.push(AttDiagnostic {
                    line: line_number + 1,
                    kind: AttDiagnosticKind::UnmatchedGroup,
                    text: name.to_string(),
                });
                node_stack.push((indent, None));
            }
        } else if trimmed == end_separator {
            node_stack.pop();
        } else if trimmed.contains(&name_separator) {
            let attributes = parse_attribute_line(trimmed, &name_separator, &value_separator)?;
            let malformed_parts: Vec<&str> = trimmed.split(&value_separator)
                .map(str::trim)
                .filter(|part| !part.is_empty() && !part.contains(&name_separator))
                .collect();
            if !malformed_parts.is_empty() || attributes.is_empty() {
                report.diagnostics.push(AttDiagnostic {
                    line: line_number + 1,
                    kind: AttDiagnosticKind::MalformedAttribute,
                    text: trimmed.to_string(),
                });
            }

            if let Some(Some(node_id)) = node_stack.last().map(|(_, id)| id) {
                let interned_attrs: Vec<(StringId, StringId)> = attributes
                    .iter()
                    .map(|(key, value)| (store.intern_string(key), store.intern_string(value)))
                    .collect();
                if let Some(node) = store.get_node_mut(*node_id) {
                    if let NodeKind::Group(ref mut group) = node.kind {
                        group.attributes.extend(interned_attrs.into_iter().map(|(key, value)| Attribute { key, value }));
                        report.attributes_attached += attributes.len();
                    }
                }
            } else {
                report.diagnostics.push(AttDiagnostic {
                    line: line_number + 1,
                    kind: AttDiagnosticKind::AttributeOutsideGroup,
                    text: trimmed.to_string(),
                });
            }
        } else {
            report.diagnostics.push(AttDiagnostic {
                line: line_number + 1,
                kind: AttDiagnosticKind::UnrecognizedLine,
                text: trimmed.to_string(),
            });
        }
    }

    Ok(report)
}

fn count_indentation(line: &str) -> usize {
    line.chars().take_while(|c| c.is_whitespace()).count()
}

fn find_root_group_by_name(store: &Store, name: &str, used: &HashSet<NodeId>) -> Option<NodeId> {
    for root_id in store.roots().iter().copied() {
        let Some(root) = store.get_node(root_id) else { continue };
        let mut child = root.first_child;
        while let Some(model_id) = child {
            let Some(model) = store.get_node(model_id) else { break };
            let mut group_id = model.first_child;
            while let Some(id) = group_id {
                if !used.contains(&id) {
                    if let Some(node) = store.get_node(id) {
                        if let NodeKind::Group(group) = &node.kind {
                            if store.get_string(group.name) == name {
                                return Some(id);
                            }
                        }
                        group_id = node.next;
                    } else {
                        break;
                    }
                } else {
                    group_id = store.get_node(id).and_then(|node| node.next);
                }
            }
            child = model.next;
        }
    }
    None
}

fn find_child_group_by_name(
    store: &Store,
    parent: NodeId,
    name: &str,
    used: &HashSet<NodeId>,
) -> Option<NodeId> {
    let mut child = store.get_node(parent).and_then(|node| node.first_child);
    while let Some(id) = child {
        if !used.contains(&id) {
            if let Some(node) = store.get_node(id) {
                if let NodeKind::Group(group) = &node.kind {
                    if store.get_string(group.name) == name {
                        return Some(id);
                    }
                }
                child = node.next;
                continue;
            }
        }
        child = store.get_node(id).and_then(|node| node.next);
    }
    None
}

fn parse_attribute_line<'a>(
    line: &'a str,
    name_separator: &str,
    value_separator: &str,
) -> Result<Vec<(&'a str, &'a str)>, ParseError> {
    let mut attributes = Vec::new();
    for part in line.split(value_separator) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((key, raw_value)) = part.split_once(name_separator) {
            let key = key.trim();
            let raw_value = raw_value.trim();
            let value = if raw_value.len() >= 2
                && ((raw_value.starts_with('\'') && raw_value.ends_with('\''))
                    || (raw_value.starts_with('"') && raw_value.ends_with('"')))
            {
                &raw_value[1..raw_value.len() - 1]
            } else {
                raw_value
            };
            attributes.push((key, value));
        }
    }
    Ok(attributes)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::node::{FileNode, GroupNode, ModelNode, NodeKind};

    #[test]
    fn parses_cadc_header_and_matches_top_level_model_groups() {
        let mut store = Store::new();
        let info = store.intern_string("info");
        let empty = store.intern_string("");
        let encoding = store.intern_string("UTF-8");
        let file = store.new_node(NodeKind::File(FileNode {
            info,
            note: empty,
            date: empty,
            user: empty,
            encoding,
            path: empty,
        }));
        store.push_node_context(file);
        let project = store.intern_string("P");
        let model_name = store.intern_string("M");
        let model = store.new_node(NodeKind::Model(ModelNode {
            project,
            name: model_name,
            first_color: None,
        }));
        store.push_node_context(model);
        let hull_name = store.intern_string("Hull");
        let hull = store.new_node(NodeKind::Group(GroupNode {
            name: hull_name,
            translation: glam::Vec3::ZERO,
            material: 0,
            transparency: 0,
            id: -1,
            bbox_world: crate::math::BBox3::new(),
            first_geometry: None,
            attributes: Vec::new(),
        }));
        store.push_node_context(hull);
        let panel_name = store.intern_string("Panel");
        let panel = store.new_node(NodeKind::Group(GroupNode {
            name: panel_name,
            translation: glam::Vec3::ZERO,
            material: 0,
            transparency: 0,
            id: -1,
            bbox_world: crate::math::BBox3::new(),
            first_geometry: None,
            attributes: Vec::new(),
        }));
        store.pop_node_context();
        store.pop_node_context();
        store.pop_node_context();

        let att = concat!(
            "CADC_Attributes_File v1.0, start_separator: NEW, end_separator: END, name_end:=, sep: &end&\n",
            "NEW Header Information\n",
            "FORMAT_VERSION=1&end&SOURCE='test'\n",
            "END\n",
            "NEW Hull\n",
            "CODE=HULL-01&end&DESCRIPTION='Outer shell'\n",
            "  NEW Panel\n",
            "  MATERIAL='Steel'\n",
            "  END\n",
            "END\n",
        );

        parse_att(att, &mut store).expect("ATT should parse");

        let group_attributes = |id: NodeId, store: &Store| -> Vec<(String, String)> {
            match &store.get_node(id).unwrap().kind {
                NodeKind::Group(group) => group.attributes.iter().map(|attribute| (
                    store.get_string(attribute.key).to_string(),
                    store.get_string(attribute.value).to_string(),
                )).collect(),
                _ => panic!("expected group"),
            }
        };
        assert_eq!(group_attributes(hull, &store), vec![
            ("CODE".to_string(), "HULL-01".to_string()),
            ("DESCRIPTION".to_string(), "Outer shell".to_string()),
        ]);
        assert_eq!(group_attributes(panel, &store), vec![
            ("MATERIAL".to_string(), "Steel".to_string()),
        ]);
        let header_attributes: Vec<(String, String)> = store.att_header_attributes().iter()
            .map(|(key, value)| (store.get_string(*key).to_string(), store.get_string(*value).to_string()))
            .collect();
        assert_eq!(header_attributes, vec![
            ("FORMAT_VERSION".to_string(), "1".to_string()),
            ("SOURCE".to_string(), "test".to_string()),
        ]);
    }
    #[test]
    fn reports_malformed_header_fragments_even_when_valid_attributes_exist() {
        let mut store = Store::new();
        let att = concat!(
            "CADC_Attributes_File v1.0, start_separator: NEW, end_separator: END, name_end:=, sep: &end&\n",
            "NEW Header Information\n",
            "VALID=kept&end&BROKEN_FRAGMENT&end&\n",
            "END\n",
        );

        let report = parse_att_with_report(att, &mut store).expect("ATT header should parse");
        assert_eq!(report.diagnostics.len(), 1);
        assert_eq!(report.diagnostics[0].line, 3);
        assert_eq!(report.diagnostics[0].kind, AttDiagnosticKind::MalformedAttribute);
        let attrs: Vec<(String, String)> = store.att_header_attributes().iter()
            .map(|(key, value)| (store.get_string(*key).to_string(), store.get_string(*value).to_string()))
            .collect();
        assert_eq!(attrs, vec![("VALID".to_string(), "kept".to_string())]);
    }

    #[test]
    fn reports_unmatched_groups_and_prevents_attribute_misattachment() {
        let mut store = Store::new();
        let empty = store.intern_string("");
        let file = store.new_node(NodeKind::File(FileNode {
            info: empty, note: empty, date: empty, user: empty, encoding: empty, path: empty,
        }));
        store.push_node_context(file);
        let project = store.intern_string("P");
        let model_name = store.intern_string("M");
        let model = store.new_node(NodeKind::Model(ModelNode {
            project, name: model_name, first_color: None,
        }));
        store.push_node_context(model);
        let hull_name = store.intern_string("Hull");
        let hull = store.new_node(NodeKind::Group(GroupNode {
            name: hull_name,
            translation: glam::Vec3::ZERO,
            material: 0,
            transparency: 0,
            id: -1,
            bbox_world: crate::math::BBox3::new(),
            first_geometry: None,
            attributes: Vec::new(),
        }));
        store.pop_node_context();
        store.pop_node_context();

        let att = concat!(
            "NEW Hull\n",
            "CODE:=good&end&\n",
            "  NEW Missing\n",
            "    LOST:=must-not-attach&end&\n",
            "  END\n",
            "AFTER:=still-good&end&\n",
            "unexpected record\n",
        );
        let report = parse_att_with_report(att, &mut store).expect("ATT diagnostics parse");
        assert_eq!(report.matched_groups, 1);
        assert_eq!(report.unmatched_groups, 1);
        assert_eq!(report.attributes_attached, 2);
        assert!(report.diagnostics.iter().any(|d| d.kind == AttDiagnosticKind::UnmatchedGroup && d.text == "Missing"));
        assert!(report.diagnostics.iter().any(|d| d.kind == AttDiagnosticKind::AttributeOutsideGroup));
        assert!(report.diagnostics.iter().any(|d| d.kind == AttDiagnosticKind::UnrecognizedLine));
        let attrs = match &store.get_node(hull).unwrap().kind {
            NodeKind::Group(group) => group.attributes.iter()
                .map(|a| store.get_string(a.key).to_string())
                .collect::<Vec<_>>(),
            _ => panic!("expected group"),
        };
        assert_eq!(attrs, vec!["CODE", "AFTER"]);
    }

}
