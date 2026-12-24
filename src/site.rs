//! Where a turn's shell calls run when that is not the project's VM. The window never sets one. The console program does for a
//! project whose owner chose a folder of this computer, and then no VM is asked for anything.
use crate::{prompt::TOOL_JSON, Result, Stop};

pub trait Site: Send + Sync {
    /// What the model is told in place of prompt::SYSTEM. It begins with WORKSPACE, and its first line ends the workspace's name.
    fn system(&self) -> String;
    /// One script with its time limit in seconds: the output as the model gets it, and the exit code.
    fn execute(&self, script: &str, limit: u64, stop: &Stop) -> Result<(String, i32)>;
}

/// How the system prompt of such a chat begins. The tool goes by it, because the clients are given nothing else that tells the two
/// kinds of chat apart, and several turns of both kinds can run side by side.
pub const WORKSPACE: &str = "Workspace: Windows, ";
/// prompt::TOOL_JSON for a shell that is PowerShell.
const TOOL: &str = "{\"name\": \"shell\", \"description\": \"Runs a Windows PowerShell 5.1 script. For checks set $ErrorActionPreference='Stop'.\", \"input_schema\": {\"type\": \"object\", \"properties\": {\"script\": {\"type\": \"string\", \"description\": \"The PowerShell script.\"}, \"timeout_s\": {\"type\": \"integer\", \"minimum\": 1, \"maximum\": 3600, \"description\": \"Seconds the call may run. Leave out for the project default.\"}, \"memory\": {\"type\": \"string\", \"description\": \"Leave out of normal calls. A complete handoff: requirements, decisions, verified state, files, next action. It replaces the earlier context once this call's script has run, so the call still needs a script: any short command will do.\"}}, \"required\": [\"script\"]}}";

/// The shell tool as a chat with this system prompt is given it.
pub fn tool(system: &str) -> &'static str { if system.starts_with(WORKSPACE) { TOOL } else { TOOL_JSON } }
/// What a question beside such a chat is told, by a subagent or for a handoff: the workspace, and then what is asked of it. For a
/// chat with a VM it is only the latter, because claude_native.rs names the VM itself.
pub fn beside(system: &str, asked: &str) -> String {
    match system.lines().next().filter(|l| l.starts_with(WORKSPACE)) { Some(place) => format!("{place}{} {asked}", crate::claude_native::CLIENT_NOTE), None => asked.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{prompt, V};
    use serde_json::json;
    /// Only the shell itself is another one. All that a turn reads from a call is asked for in the same words.
    #[test]
    fn the_tool_of_a_folder_differs_from_the_vms_only_in_the_shell() {
        let [mut vm, mut own] = [prompt::SYSTEM, "Workspace: Windows, C:\\a.\nMore."].map(|s| serde_json::from_str::<V>(tool(s)).unwrap());
        assert!(own["description"].as_str().unwrap().contains("PowerShell 5.1") && own != vm);
        for t in [&mut vm, &mut own] { t["description"] = json!(""); t["input_schema"]["properties"]["script"]["description"] = json!("") }
        assert_eq!(own, vm);
        let asked = |system: &str| beside(system, "Write it.");
        assert_eq!((asked("Workspace: Windows, C:\\a.\nMore.").as_str(), asked(prompt::SYSTEM).as_str(), asked("").as_str()),
            ("Workspace: Windows, C:\\a. # Environment describes the client only, not the workspace. Write it.", "Write it.", "Write it."));
    }
}
