//! Project sidebar organization from the installed Python app; folder identities do not change.
use crate::{profile, V};
use std::{collections::{BTreeMap,BTreeSet},fs,path::{Path,PathBuf},time::SystemTime};

#[derive(Default)]
pub struct State {
    pub sort:String,
    pub groups:BTreeMap<String,String>,
    pub collapsed:BTreeSet<String>,
    pub hidden:BTreeSet<String>,
    pub show_hidden:bool,
    pub show_archived:bool,
}
impl State {
    pub fn load(cfg:&V)->Self {
        let raw=&cfg["sidebar"];
        let strings=|key:&str|raw[key].as_array().into_iter().flatten().filter_map(V::as_str)
            .filter(|v|!v.is_empty()).map(String::from).collect::<BTreeSet<_>>();
        let groups=raw["groups"].as_object().into_iter().flat_map(|m|m.iter())
            .filter_map(|(id,g)|g.as_str().map(|value|(id.clone(),value.trim().to_string()))).collect();
        let mut st=Self{sort:raw["sort"].as_str().unwrap_or("recent").into(),groups,
            collapsed:strings("collapsed"),hidden:strings("hidden"),
            show_hidden:crate::truthy(&raw["show_hidden"]),show_archived:crate::truthy(&raw["show_archived"])};
        if st.sort!="name"{st.sort="recent".into();}
        st.groups.retain(|id,g|!id.is_empty() && label(g,48,true).is_ok() && !g.trim().is_empty());
        st.prune();
        st
    }
    pub fn value(&self)->V{
        crate::json!({"sort":self.sort,"groups":self.groups,"collapsed":self.collapsed,"hidden":self.hidden,
            "show_hidden":self.show_hidden,"show_archived":self.show_archived})
    }
    pub fn prune(&mut self){self.collapsed.retain(|name|self.groups.values().any(|g|g==name));}
    pub fn toggle_group(&mut self,g:&str){
        if !self.collapsed.remove(g) && self.groups.values().any(|x|x==g){self.collapsed.insert(g.into());}
    }
    pub fn set_sort(&mut self, mode: &str) -> Result<(), String> {
        let m = mode.trim().to_lowercase();
        if m != "recent" && m != "name" { return Err("Sort must be recent or name.".into()) }
        self.sort = m;
        Ok(())
    }
    pub fn set_group(&mut self, proj_id: &str, group_name: &str) -> Result<(), String> {
        let clean = label(group_name, 48, true)?;
        if clean.is_empty() { self.groups.remove(proj_id); } else { self.groups.insert(proj_id.into(), clean); }
        self.prune();
        Ok(())
    }
    pub fn set_hidden(&mut self, proj_id: &str, hidden: bool) {
        if hidden { self.hidden.insert(proj_id.into()); } else { self.hidden.remove(proj_id); }
    }
}
/// SidebarManager.rename (allow_empty false) and set_group (true): the stripped value, checked after stripping.
pub fn label(raw:&str,max:usize,allow_empty:bool)->Result<String,String>{
    let value=crate::py_strip(raw);
    if (!allow_empty&&value.is_empty())||value.chars().count()>max||value.contains(['\0','\r','\n']){
        return Err(if allow_empty {format!("Group name must be up to {max} single-line characters.")} else {format!("Project name must be 1 to {max} single-line characters.")})
    }
    Ok(value.into())
}
#[derive(Clone)]
pub enum Row { Group(String), Project(PathBuf) }
pub fn rows(data:&Path,st:&State,lit:&[PathBuf])->Vec<(Row,String)>{
    struct Item { p:PathBuf,id:String,name:String,hidden:bool,archived:bool,updated:SystemTime }
    fn touched(p:&Path)->SystemTime{
        fs::metadata(p).and_then(|m|m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
    }
    let mut items:Vec<_>=profile::projects(data).into_iter().filter_map(|p|{
        let id=p.file_name()?.to_str()?.to_string();
        let hidden=st.hidden.contains(&id);
        let archived=profile::archived(&p);
        if (hidden&&!st.show_hidden)||(archived&&!st.show_archived){return None}
        let name=profile::project_name(&p);
        let updated=profile::chats(&p).into_iter().map(|chat|touched(&chat))
            .chain([touched(&p),touched(&p.join("project.json"))]).max().unwrap_or(SystemTime::UNIX_EPOCH);
        Some(Item{p,id,name,hidden,archived,updated})
    }).collect();
    items.sort_by(|a,b|{
        let key=|x:&Item|(x.name.to_lowercase(),x.id.clone());
        if st.sort=="name"{key(a).cmp(&key(b))}else{b.updated.cmp(&a.updated).then_with(||key(a).cmp(&key(b)))}
    });
    let mut groups=BTreeMap::<String,Vec<Item>>::new();
    let mut ungrouped=vec![];
    for p in items{
        if let Some(g)=st.groups.get(&p.id){groups.entry(g.clone()).or_default().push(p);}
        else{ungrouped.push(p);}
    }
    // App.refresh marks a project with a turn running behind the window: '● ' takes the last two spaces of its indent.
    let entry=|p:Item,indent:bool|{
        let prefix=match (lit.contains(&p.p),indent) { (true,true)=>"  ● ", (true,false)=>"● ", (false,true)=>"    ", (false,false)=>"  " };
        let text=format!("{prefix}{}{}{}",p.name,if p.hidden{" [hidden]"}else{""},if p.archived{" [archived]"}else{""});
        (Row::Project(p.p),text)
    };
    let mut out=vec![];
    let mut groups:Vec<_>=groups.into_iter().collect();
    groups.sort_by_key(|(name,_)|name.to_lowercase());
    for (name,members) in groups{
        let closed=st.collapsed.contains(&name);
        out.push((Row::Group(name.clone()),format!(" {} {name} ({})",if closed{"▸"}else{"▾"},members.len())));
        if !closed{out.extend(members.into_iter().map(|p|entry(p,true)));}
    }
    out.extend(ungrouped.into_iter().map(|p|entry(p,false)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;
    struct Scratch(PathBuf);
    impl Drop for Scratch{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}
    #[test]
    fn groups_hide_and_rename_do_not_move_project_or_change_state() {
        let temp=Scratch(std::env::temp_dir().join(format!("bf-sidebar-{}",crate::token_hex(9))));
        fs::create_dir(&temp.0).unwrap();
        let a=profile::create(&temp.0,"Zulu").unwrap();
        let b=profile::create(&temp.0,"Alpha").unwrap();
        let aid=a.file_name().unwrap().to_string_lossy().to_string();
        let mut st=State::load(&json!({"sidebar":{"sort":"name"}}));
        st.groups.insert(aid.clone(),"Group".into());
        assert!(matches!(&rows(&temp.0,&st,&[])[1].0,Row::Project(p) if p==&a));
        st.toggle_group("Group");
        assert_eq!(rows(&temp.0,&st,&[]).len(),2);
        st.hidden.insert(aid);
        assert!(matches!(&rows(&temp.0,&st,&[])[0].0,Row::Project(p) if p==&b));
        st.show_hidden=true;
        st.toggle_group("Group");
        assert!(rows(&temp.0,&st,&[])[1].1.contains("[hidden]"));
        let note=a.join("unchanged.txt");
        fs::write(&note,b"same project").unwrap();
        profile::rename_project(&temp.0,&a," Renamed ").unwrap();
        assert_eq!(profile::project_name(&a),"Renamed");
        assert_eq!(fs::read(&note).unwrap(),b"same project");
        assert!(profile::rename_project(&temp.0,&a,"not\none line").is_err());
        assert!(profile::rename_project(&temp.0,a.join("nested").as_path(),"No").is_err());
    }

    #[test]
    fn test_groups_sort_hide_show_zero_disk_nesting() {
        use std::time::Duration;
        let temp = Scratch(std::env::temp_dir().join(format!("bf-sidebar-full-{}", crate::token_hex(9))));
        fs::create_dir(&temp.0).unwrap();
        let base_time = SystemTime::now() + Duration::from_secs(60);
        let mkproj = |pid: &str, name: &str, offset_secs: u64, archived: bool| -> PathBuf {
            let p = temp.0.join(pid);
            fs::create_dir(&p).unwrap();
            let meta = if archived { json!({"name": name, "state": "archived"}) } else { json!({"name": name}) };
            let mp = p.join("project.json");
            fs::write(&mp, meta.to_string()).unwrap();
            let f = fs::File::options().write(true).open(&mp).unwrap();
            f.set_modified(base_time + Duration::from_secs(offset_secs)).unwrap();
            p
        };
        mkproj("p1", "Zeta", 3000, false);
        mkproj("p2", "Alpha", 1000, false);
        mkproj("p3", "Middle", 2000, false);
        let p4 = mkproj("p4", "OldArc", 4000, true);

        let mut st = State::load(&json!({}));
        let ids = |rs: &[(Row, String)]| -> Vec<String> {
            rs.iter().filter_map(|(r, _)| match r {
                Row::Project(p) => Some(p.file_name().unwrap().to_string_lossy().into_owned()),
                Row::Group(_) => None,
            }).collect()
        };
        let dirs = || -> Vec<String> {
            let mut d: Vec<String> = fs::read_dir(&temp.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            d.sort();
            d
        };

        // Default: recent sort, archived hidden.
        assert_eq!(ids(&rows(&temp.0, &st, &[])), vec!["p1", "p3", "p2"]);
        // Name sort.
        st.set_sort("name").unwrap();
        assert_eq!(ids(&rows(&temp.0, &st, &[])), vec!["p2", "p3", "p1"]);
        assert!(st.set_sort("invalid").is_err());

        // Collapsible groups — zero folders created on disk!
        st.set_group("p1", "Work").unwrap();
        st.set_group("p2", "Work").unwrap();
        assert_eq!(dirs(), vec!["p1", "p2", "p3", "p4"]);
        let r = rows(&temp.0, &st, &[]);
        let summary = |rs: &[(Row, String)]| -> Vec<(&'static str, String)> {
            rs.iter().map(|(row, _)| match row {
                Row::Group(g) => ("group", g.clone()),
                Row::Project(p) => ("project", p.file_name().unwrap().to_string_lossy().into_owned()),
            }).collect()
        };
        assert_eq!(summary(&r), vec![("group", "Work".into()), ("project", "p2".into()), ("project", "p1".into()), ("project", "p3".into())]);
        assert!(r[0].1.contains("▾ Work (2)"), "{}", r[0].1);

        st.toggle_group("Work");
        let r = rows(&temp.0, &st, &[]);
        assert_eq!(summary(&r), vec![("group", "Work".into()), ("project", "p3".into())]);
        assert!(r[0].1.contains("▸ Work (2)"), "{}", r[0].1);

        // Hide/Show is purely metadata and separate from Archive lifecycle.
        st.toggle_group("Work");
        st.set_hidden("p3", true);
        let p3_json: V = serde_json::from_str(&fs::read_to_string(temp.0.join("p3/project.json")).unwrap()).unwrap();
        assert_eq!(p3_json, json!({"name": "Middle"}));
        assert!(!ids(&rows(&temp.0, &st, &[])).contains(&"p3".to_string()));

        st.show_hidden = true;
        let shown_ids = ids(&rows(&temp.0, &st, &[]));
        assert!(shown_ids.contains(&"p3".to_string()));
        assert!(!shown_ids.contains(&"p4".to_string()));

        st.show_archived = true;
        let r = rows(&temp.0, &st, &[]);
        let by_id: BTreeMap<String, String> = r.into_iter().filter_map(|(row, label)| match row {
            Row::Project(p) => Some((p.file_name().unwrap().to_string_lossy().into_owned(), label)),
            Row::Group(_) => None,
        }).collect();
        assert!(by_id["p3"].contains("[hidden]"), "{}", by_id["p3"]);
        assert!(by_id["p4"].contains("[archived]"), "{}", by_id["p4"]);
        assert!(!by_id["p4"].contains("[hidden]"));
        assert!(!by_id["p3"].contains("[archived]"));
        let p4_json: V = serde_json::from_str(&fs::read_to_string(p4.join("project.json")).unwrap()).unwrap();
        assert_eq!(p4_json["state"], "archived");

        // Corrupted sidebar config falls back safely.
        let bad_st = State::load(&json!({"sidebar": "not-a-dict"}));
        assert_eq!(bad_st.sort, "recent");
    }

    /// App.refresh: a project with a turn running behind the window is marked '● ', in place of the last two spaces
    /// of its indent, so a grouped one keeps its place under the heading.
    #[test]
    fn running_marker_keeps_the_group_indent() {
        let temp=Scratch(std::env::temp_dir().join(format!("bf-sidebar-lit-{}",crate::token_hex(9))));
        fs::create_dir(&temp.0).unwrap();
        let a=profile::create(&temp.0,"Grouped").unwrap();
        let b=profile::create(&temp.0,"Loose").unwrap();
        let mut st=State::load(&json!({"sidebar":{"sort":"name"}}));
        st.set_group(a.file_name().unwrap().to_str().unwrap(),"G").unwrap();
        let labels=|lit:&[PathBuf]|rows(&temp.0,&st,lit).into_iter().map(|(_,l)|l).collect::<Vec<_>>();
        assert_eq!(labels(&[]),vec![" ▾ G (1)","    Grouped","  Loose"]);
        assert_eq!(labels(&[a.clone(),b.clone()]),vec![" ▾ G (1)","  ● Grouped","● Loose"]);
    }

    /// test_deskui.py::test_rename_updates_only_project_json_name_no_folder_move, and set_group's limits.
    #[test]
    fn test_rename_updates_only_project_json_name_no_folder_move() {
        let temp=Scratch(std::env::temp_dir().join(format!("bf-sidebar-rename-{}",crate::token_hex(9))));
        fs::create_dir(&temp.0).unwrap();
        let p=temp.0.join("p1");
        fs::create_dir(&p).unwrap();
        fs::write(p.join("project.json"),json!({"name":"Alpha","state":"archived","archived_at":"2026-12-13T00:00:00Z","keep":42}).to_string()).unwrap();
        profile::rename_project(&temp.0,&p,"  Beta Display  ").unwrap();
        assert!(p.is_dir());
        let names:Vec<_>=fs::read_dir(&temp.0).unwrap().flatten().map(|e|e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names,vec!["p1"]);
        let saved:V=serde_json::from_slice(&fs::read(p.join("project.json")).unwrap()).unwrap();
        assert_eq!(saved,json!({"name":"Beta Display","state":"archived","archived_at":"2026-12-13T00:00:00Z","keep":42}));
        let long="x".repeat(81);
        for bad in ["","   ","bad\0name","line1\nline2",long.as_str()] {
            assert_eq!(profile::rename_project(&temp.0,&p,bad),Err("Project name must be 1 to 80 single-line characters.".into()),"{bad:?}");
        }
        // The name is checked once stripped, as SidebarManager.rename does.
        assert_eq!(label("Name\r\n",80,false),Ok("Name".into()));
        assert_eq!(label(&"x".repeat(80),80,false).map(|v|v.len()),Ok(80));
        assert_eq!(label("   ",48,true),Ok(String::new()));
        let long="g".repeat(49);
        for bad in [long.as_str(),"a\nb","a\0"] {
            assert_eq!(label(bad,48,true),Err("Group name must be up to 48 single-line characters.".into()),"{bad:?}");
        }
    }
}

