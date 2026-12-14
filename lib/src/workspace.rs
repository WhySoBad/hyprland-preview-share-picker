//! Workspace choices supplied by the desktop portal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// Portal-local capture identifier, not the Hyprland workspace number.
    pub id: u64,
    pub name: String,
    pub outputs: Vec<String>,
}

impl Workspace {
    /// Parse a byte-length-prefixed workspace sharing list provided by the
    /// `XDPH_WORKSPACE_SHARING_LIST_V3` env, which is set by the hyprland desktop portal.
    ///
    /// see: <https://github.com/hyprwm/xdg-desktop-portal-hyprland/blob/4a29b0e06e7700e61c9c30edbc7e5b143b7b7900/src/shared/ScreencopyShared.cpp#L113-L118>
    pub fn parse_list_v3(mut list: &str) -> Vec<Self> {
        let mut choices = Vec::new();
        while !list.is_empty() {
            let Some((id, rest)) = list.split_once("[HN>]") else {
                log::warn!("found no workspace id separator in V3 list");
                break;
            };
            let Ok(id) = id.parse::<u64>() else {
                log::warn!("workspace id cannot be parsed to unsigned integer");
                break;
            };
            if id == 0 {
                log::warn!("workspace id must be nonzero");
                break;
            }
            list = rest;
            let Some(name) = take_string(&mut list) else {
                log::warn!("invalid or incomplete length-prefixed workspace name");
                break;
            };
            let Some(rest) = list.strip_prefix("[HM>]") else {
                log::warn!("found no workspace output separator in V3 list");
                break;
            };
            let Some((count, rest)) = rest.split_once(':') else {
                log::warn!("found no workspace output count separator in V3 list");
                break;
            };
            let Ok(count) = count.parse::<u32>() else {
                log::warn!("workspace output count cannot be parsed to unsigned integer");
                break;
            };
            list = rest;
            let mut outputs = Vec::new();
            for _ in 0..count {
                let Some(output) = take_string(&mut list) else {
                    log::warn!("invalid or incomplete length-prefixed workspace output name");
                    return choices;
                };
                outputs.push(output.to_owned());
            }
            let Some(rest) = list.strip_prefix("[HE>]") else {
                log::warn!("found no workspace end separator in V3 list");
                break;
            };
            list = rest;
            choices.push(Self { id, name: name.to_owned(), outputs });
        }
        choices
    }

    /// Parse the earlier `XDPH_WORKSPACE_SHARING_LIST_V2` format.
    ///
    /// see: <https://github.com/hyprwm/xdg-desktop-portal-hyprland/blob/4a29b0e06e7700e61c9c30edbc7e5b143b7b7900/src/shared/ScreencopyShared.cpp#L119>
    pub fn parse_list_v2(mut list: &str) -> Vec<Self> {
        let mut choices = Vec::new();
        while !list.is_empty() {
            let Some(name) = take_string(&mut list) else {
                log::warn!("invalid or incomplete length-prefixed workspace name");
                break;
            };
            let Some((id, rest)) = list.strip_prefix(':').and_then(|rest| rest.split_once(';')) else {
                log::warn!("found no workspace id or end separator in V2 list");
                break;
            };
            let Ok(id) = id.parse::<u64>() else {
                log::warn!("workspace id cannot be parsed to unsigned integer");
                break;
            };
            if id == 0 {
                log::warn!("workspace id must be nonzero");
                break;
            }
            list = rest;
            choices.push(Self { id, name: name.to_owned(), outputs: Vec::new() });
        }
        choices
    }

    /// Sort numbered workspaces numerically, then named workspaces alphabetically.
    pub fn sort_by_name(workspaces: &mut [Self]) {
        workspaces.sort_by_cached_key(|workspace| {
            let number = workspace.name.parse::<u64>().ok();
            (number.is_none(), number, workspace.name.to_lowercase())
        });
    }

    /// Selection string understood by the workspace-aware portal.
    ///
    /// see: <https://github.com/hyprwm/xdg-desktop-portal-hyprland/blob/4a29b0e06e7700e61c9c30edbc7e5b143b7b7900/src/shared/ScreencopyShared.cpp#L188-L205>
    pub fn selection(&self) -> String {
        format!("workspace-id:{}", self.id)
    }
}

fn take_string<'a>(input: &mut &'a str) -> Option<&'a str> {
    let (length, rest) = input.split_once(':')?;
    let length = length.parse::<usize>().ok()?;
    let value = rest.get(..length)?;
    *input = rest.get(length..)?;
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v3_names_and_outputs() {
        let choices = Workspace::parse_list_v3("42[HN>]11:Development[HM>]2:4:DP-16:HDMI-A[HE>]7[HN>]2:é[HM>]0:[HE>]");
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0].outputs, ["DP-1", "HDMI-A"]);
        assert_eq!(choices[1].name, "é");
        assert_eq!(choices[0].selection(), "workspace-id:42");
    }

    #[test]
    fn v3_delimiters_and_incomplete_record() {
        let name = "special:[HN>]\né";
        let record = format!("9[HN>]{}:{name}[HM>]0:[HE>]", name.len());
        assert_eq!(
            Workspace::parse_list_v3(&format!("{record}10[HN>]8:short")),
            vec![Workspace { id: 9, name: name.into(), outputs: vec![] },]
        );
        assert!(Workspace::parse_list_v3("18446744073709551616[HN>]1:a[HM>]0:[HE>]").is_empty());
    }

    #[test]
    fn sorts_numbered_and_named_workspaces_by_name() {
        let names = ["1", "5", "4", "10", "Zulu", "alpha", "2", "Beta"];
        let mut workspaces: Vec<_> = names
            .iter()
            .enumerate()
            .map(|(index, name)| Workspace { id: (index + 1) as u64, name: (*name).into(), outputs: vec![] })
            .collect();
        Workspace::sort_by_name(&mut workspaces);
        assert_eq!(
            workspaces.iter().map(|workspace| workspace.name.as_str()).collect::<Vec<_>>(),
            ["1", "2", "4", "5", "10", "alpha", "Beta", "Zulu"]
        );
        assert_eq!(workspaces[2].selection(), "workspace-id:3");
    }

    #[test]
    fn malformed_records_preserve_complete_choices() {
        let valid_v3 = "1[HN>]1:a[HM>]0:[HE>]";
        let valid_v2 = "1:a:1;";
        let expected = vec![Workspace { id: 1, name: "a".into(), outputs: vec![] }];
        for tail in [
            "missing-id-separator",
            "x[HN>]1:b[HM>]0:[HE>]",
            "0[HN>]1:b[HM>]0:[HE>]",
            "2[HN>]2:b",
            "2[HN>]1:b",
            "2[HN>]1:b[HM>]0",
            "2[HN>]1:b[HM>]x:[HE>]",
            "2[HN>]1:b[HM>]1:4:DP",
            "2[HN>]1:b[HM>]0:",
        ] {
            assert_eq!(Workspace::parse_list_v3(&format!("{valid_v3}{tail}")), expected, "{tail}");
        }
        for tail in ["2:b", "1:b", "1:b:x;", "1:b:0;", "1:b:2"] {
            assert_eq!(Workspace::parse_list_v2(&format!("{valid_v2}{tail}")), expected, "{tail}");
        }
    }

    #[test]
    fn v2_and_invalid_input() {
        assert_eq!(Workspace::parse_list_v2("5:a:;é:9;")[0].name, "a:;é");
        assert!(Workspace::parse_list_v3("1[HN>]1:é[HM>]0:[HE>]").is_empty());
        assert!(Workspace::parse_list_v3("0[HN>]1:a[HM>]0:[HE>]").is_empty());
        assert_eq!(Workspace::parse_list_v2("1:a:2;3:xy").len(), 1);
        assert!(Workspace::parse_list_v2("1:a:0;").is_empty());
    }
}
