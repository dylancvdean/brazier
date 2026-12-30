use crate::{
    Desktop, Page,
    daemon::Daemon,
    session::{Event, Job},
    workspace::Action,
};
use anyhow::Result;
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::{Context, Div, Window};
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;

macro_rules! register_domains {
    ($($domain:ident => { pages: [$($page:pat_param),+], actions: [$($action:pat_param),+] }),+ $(,)?) => {
        $(pub(crate) mod $domain;)+

        pub(super) fn render(view: &Desktop, pane: Div, window: &Window, cx: &Context<Desktop>) -> Div {
            match view.page {
                $($($page)|+ => $domain::render(view, pane, window, cx),)+
            }
        }

        pub(super) async fn visit(api: &Daemon, page: &Page) -> Result<Value> {
            match page {
                $($($page)|+ => $domain::requests::visit(api, page).await,)+
            }
        }

        pub(super) async fn execute(
            api: &Daemon,
            action: Action,
            events: &UnboundedSender<Event>,
            jobs: &mut UnboundedReceiver<Job>,
            notice: &mut String,
        ) -> Result<Option<Page>> {
            match action {
                Action::Visit(page) => Ok(Some(page)),
                // One await per domain. Repeating this call for every variant
                // consumed most of a Tokio worker's stack in debug builds.
                $($($action)|+ => $domain::requests::execute(api, action, events, jobs, notice).await,)+
            }
        }
    };
}

register_domains! {
    chat => {
        pages: [Page::Chat, Page::Tools, Page::Memories, Page::Settings],
        actions: [Action::FindMemory(_), Action::MemoryQuery(_), Action::EditMemory(..), Action::DeleteMemory(_),
            Action::MemoryPreference(_), Action::Memory(_), Action::Pin(..), Action::Rename(..),
            Action::Remove(_), Action::Export(_), Action::Import(_)]
    },
    models => {
        pages: [Page::Models, Page::Downloads, Page::Build, Page::Profile(_), Page::Recommendations,
            Page::Archives(_), Page::Knowledge, Page::Runtimes, Page::Discover, Page::Files(_)],
        actions: [Action::Profile(..), Action::Build(_), Action::CancelBuild(_), Action::Bundle(_),
            Action::Recommended(..), Action::FindKnowledge(_), Action::InstallArchive(..),
            Action::Search(..), Action::Download(..), Action::Transfer(..), Action::Load(_), Action::LoadAgent(..), Action::CancelLoad(_),
            Action::ConfirmModel(_), Action::Unload, Action::Runtime(..), Action::Install(_), Action::ModelManage(_)]
    },
    platform => {
        pages: [Page::Host, Page::Devices, Page::Users, Page::Updates, Page::Preferences(_),
            Page::Customization, Page::Modes, Page::Support],
        actions: [Action::Configure(_), Action::CheckInvite(_), Action::CheckCode(..), Action::Claim(..),
            Action::Reconnect(_), Action::Forget(_), Action::SetModes(_), Action::SupportBundle(_),
            Action::Access(_), Action::RepairDevices, Action::Invite(_), Action::Revoke(..), Action::EditUser(..),
            Action::SetMemberWorkspace { .. },
            Action::IssueKey(_), Action::AddUser(_), Action::RenameHost(_), Action::RenameUser(..),
            Action::RevokeUserDevices(_), Action::ResetHostName]
    },
    agents => {
        pages: [Page::Agents, Page::Agent(_), Page::Zots],
        actions: [Action::Decide(..), Action::CompactAgent(_), Action::ForkAgent(_), Action::UndoAgent(..), Action::DeleteAgent(..),
            Action::Resume(..), Action::NewZot(..), Action::EnableZot(_), Action::CreateAgent(..), Action::Run(..),
            Action::SetAgentModel(..),
            Action::CancelRun(..), Action::AnswerQuestion(..), Action::ManageSubagent { .. }, Action::ApplyAgentWorktree(..), Action::AgentPermission(..)]
    },
    generate => {
        pages: [Page::Generate],
        actions: [Action::Generate(..), Action::CancelGenerate, Action::DeleteGeneration(_), Action::Preview(_), Action::PlayVideo(_), Action::OpenExternalVideo(_), Action::Save(..)]
    },
    voice => {
        pages: [Page::Voice],
        actions: [Action::Voice(_), Action::Dictate(_), Action::Transcribe(_)]
    },
    computer => {
        pages: [Page::Computer, Page::Control, Page::Steps(_)],
        actions: [Action::Permissions, Action::RevokeDesktop, Action::Desktop(..),
            Action::ResumeDesktop(..), Action::StartBrowser(..), Action::StartComputerTarget { .. },
            Action::SetComputerPermission(..), Action::BrowserTask(..), Action::Suggest(..),
            Action::RefreshPreview(..), Action::Submit(..), Action::DirectInput(..),
            Action::SaveComputerMemory(..), Action::ClearComputerMemories(..),
            Action::Review(..), Action::StopComputer(_), Action::DeleteComputer(_),
            Action::SetupInputGuard, Action::RequestComputerOsPermissions,
            Action::ComputerSetupInstall(..), Action::ComputerSetupCancel(_),
            Action::ComputerTransfer(..)]
    },
}
