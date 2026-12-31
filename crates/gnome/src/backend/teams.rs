//! Managing teams and channels: what the dialogs ask for, answered by Teams or, in the demo, by
//! a made-up team that changes along.

use std::collections::{HashMap, HashSet};

use store::{
    ChannelLayoutRecord, ChannelLock, ChannelRecord, Store, TeamLayoutRecord, TeamRecord,
    TeamRights,
};
use teams_core::SyncEngine as Engine;
use teams_core::{
    ChannelPrivacy, CreateTeamOutcome, DeletedChannel, GiphyRating, JoinCandidate, JoinCodeRequest,
    JoinRefusal, JoinableTeam, LeaveTeamOutcome, TagChange, TagMember, TagOutcome, TagPolicy,
    TeamChange, TeamMemberChange, TeamMemberOutcome, TeamPermission, TeamPrivacy,
    TeamSettingChange, TeamSettings, TeamTag, TeamTags,
};

#[derive(Debug, Clone)]
pub enum TeamRequest {
    Create {
        name: String,
        description: String,
        privacy: TeamPrivacy,
    },
    /// The teams to join, or those with this in their name.
    Joinable(Option<String>),
    Join {
        group_id: String,
    },
    JoinByCode(String),
    Change {
        team_id: String,
        change: TeamChange,
    },
    /// Description and privacy, for Edit Team.
    Details {
        team_id: String,
    },
    /// The bytes of a picture file.
    Picture {
        team_id: String,
        image: Vec<u8>,
    },
    Leave {
        team_id: String,
    },
    Members {
        team_id: String,
    },
    AddMembers {
        team_id: String,
        user_ids: Vec<String>,
    },
    ChangeMember {
        team_id: String,
        user_id: String,
        change: TeamMemberChange,
    },
    JoinRequests {
        team_id: String,
    },
    AnswerJoinRequest {
        team_id: String,
        user_mri: String,
        accept: bool,
    },
    CreateChannel {
        team_id: String,
        name: String,
        description: String,
        privacy: ChannelPrivacy,
    },
    ChannelDescription {
        channel_id: String,
    },
    EditChannel {
        channel_id: String,
        name: Option<String>,
        description: Option<String>,
    },
    /// Whether its replies open beside it. Read from Teams again before it is changed.
    ChannelLayout {
        channel_id: String,
        threaded: bool,
    },
    DeleteChannel {
        channel_id: String,
    },
    LeaveChannel {
        channel_id: String,
    },
    DeletedChannels {
        team_id: String,
    },
    RestoreChannel {
        team_id: String,
        channel: DeletedChannel,
    },
    Settings {
        team_id: String,
    },
    ChangeSetting {
        team_id: String,
        change: TeamSettingChange,
    },
    JoinCode {
        team_id: String,
        request: JoinCodeRequest,
    },
    Tags {
        team_id: String,
    },
    TagPeople {
        team_id: String,
        tag_id: String,
    },
    ChangeTag {
        team_id: String,
        change: TagChange,
    },
}

impl TeamRequest {
    /// The channel whose messages are shown another way after it.
    pub fn redraws(&self) -> Option<String> {
        match self {
            TeamRequest::ChannelLayout { channel_id, .. } => Some(channel_id.clone()),
            _ => None,
        }
    }

    /// Teams or channels in the sidebar are others after it.
    fn changes_sidebar(&self) -> bool {
        matches!(
            self,
            TeamRequest::Create { .. }
                | TeamRequest::Join { .. }
                | TeamRequest::JoinByCode(_)
                | TeamRequest::Change { .. }
                | TeamRequest::Leave { .. }
                | TeamRequest::CreateChannel { .. }
                | TeamRequest::EditChannel { .. }
                | TeamRequest::ChannelLayout { .. }
                | TeamRequest::DeleteChannel { .. }
                | TeamRequest::LeaveChannel { .. }
                | TeamRequest::RestoreChannel { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamPerson {
    pub user_id: String,
    pub name: String,
    pub email: Option<String>,
    pub owner: bool,
    pub guest: bool,
}

#[derive(Debug, Clone)]
pub enum TeamAnswer {
    Done,
    Joinable(Vec<JoinableTeam>),
    Details {
        description: Option<String>,
        privacy: Option<TeamPrivacy>,
    },
    Members(Vec<TeamPerson>),
    /// How many people could not be added.
    NotAdded(usize),
    /// You, or the person, are the last owner.
    LastOwner,
    NotAllowed,
    NameRefused,
    LimitReached,
    /// The code belongs to no team.
    WrongCode,
    /// Who asked to join.
    JoinRequests(Vec<JoinCandidate>),
    Refused(JoinRefusal),
    Text(String),
    DeletedChannels(Vec<DeletedChannel>),
    Settings(TeamSettings),
    Code(Option<String>),
    Tags(TagPolicy, TeamTags),
    TagPeople(Vec<TagMember>),
    Tag(TagOutcome),
}

pub type Reply = async_channel::Sender<Result<TeamAnswer, String>>;

fn left(outcome: LeaveTeamOutcome) -> TeamAnswer {
    match outcome {
        LeaveTeamOutcome::Left => TeamAnswer::Done,
        LeaveTeamOutcome::LastOwner => TeamAnswer::LastOwner,
    }
}

/// Asks Teams. The second value: the sidebar has to be read again.
pub async fn ask(engine: &Engine, request: TeamRequest) -> (Result<TeamAnswer, String>, bool) {
    let changes = request.changes_sidebar();
    let answer = answer(engine, request).await;
    let changed = changes && answer.is_ok();
    (answer.map_err(|error| error.to_string()), changed)
}

async fn answer(engine: &Engine, request: TeamRequest) -> Result<TeamAnswer, teams_core::Error> {
    Ok(match request {
        TeamRequest::Create {
            name,
            description,
            privacy,
        } => {
            // Teams may want names checked against its rules first, or allow nobody to create.
            let Some(creation) = engine.team_creation().await? else {
                return Ok(TeamAnswer::NotAllowed);
            };
            let created = engine
                .create_team(&name, &description, privacy, creation.check_name)
                .await?;
            match created {
                CreateTeamOutcome::Created { .. } => TeamAnswer::Done,
                CreateTeamOutcome::NotAllowed => TeamAnswer::NotAllowed,
                CreateTeamOutcome::NameRefused => TeamAnswer::NameRefused,
                CreateTeamOutcome::LimitReached => TeamAnswer::LimitReached,
            }
        }
        TeamRequest::Joinable(query) => {
            TeamAnswer::Joinable(engine.joinable_teams(query.as_deref()).await?)
        }
        TeamRequest::Join { group_id } => {
            engine.join_team(&group_id).await?;
            TeamAnswer::Done
        }
        TeamRequest::JoinByCode(code) => match engine.join_team_by_code(&code).await? {
            Some(_) => TeamAnswer::Done,
            None => TeamAnswer::WrongCode,
        },
        TeamRequest::Change { team_id, change } => {
            engine.change_team(&team_id, change).await?;
            TeamAnswer::Done
        }
        TeamRequest::Details { team_id } => {
            // The General channel has the description of the team.
            let description = match engine.store().team_thread_id(&team_id).ok().flatten() {
                Some(general) => engine.channel_description(&general).await.ok(),
                None => None,
            };
            let privacy = match engine.team_privacy(&team_id).await {
                Ok(privacy) => privacy,
                Err(error) => {
                    log::warn!("edit team: privacy not read: {error}");
                    None
                }
            };
            TeamAnswer::Details {
                description,
                privacy,
            }
        }
        TeamRequest::Picture { team_id, image } => {
            let picture = teams_core::prepare_group_picture(&image)?;
            engine.set_team_picture(&team_id, picture).await?;
            TeamAnswer::Done
        }
        TeamRequest::Leave { team_id } => left(engine.leave_team(&team_id).await?),
        TeamRequest::Members { team_id } => {
            let members = engine.team_members(&team_id).await?;
            TeamAnswer::Members(members.into_iter().filter_map(person).collect())
        }
        TeamRequest::AddMembers { team_id, user_ids } => {
            TeamAnswer::NotAdded(engine.add_team_members(&team_id, &user_ids).await?)
        }
        TeamRequest::ChangeMember {
            team_id,
            user_id,
            change,
        } => match engine
            .change_team_member(&team_id, &user_id, change)
            .await?
        {
            TeamMemberOutcome::Changed => TeamAnswer::Done,
            TeamMemberOutcome::LastOwner => TeamAnswer::LastOwner,
        },
        TeamRequest::JoinRequests { team_id } => {
            TeamAnswer::JoinRequests(engine.join_candidates(&team_id).await?)
        }
        TeamRequest::AnswerJoinRequest {
            team_id,
            user_mri,
            accept,
        } => match engine
            .answer_join_request(&team_id, &user_mri, accept)
            .await?
        {
            None => TeamAnswer::Done,
            Some(refusal) => TeamAnswer::Refused(refusal),
        },
        TeamRequest::CreateChannel {
            team_id,
            name,
            description,
            privacy,
        } => {
            engine
                .create_channel(&team_id, &name, &description, privacy)
                .await?;
            TeamAnswer::Done
        }
        TeamRequest::ChannelDescription { channel_id } => {
            TeamAnswer::Text(engine.channel_description(&channel_id).await?)
        }
        TeamRequest::EditChannel {
            channel_id,
            name,
            description,
        } => {
            engine
                .edit_channel(&channel_id, name.as_deref(), description.as_deref())
                .await?;
            TeamAnswer::Done
        }
        TeamRequest::ChannelLayout {
            channel_id,
            threaded,
        } => {
            engine.refresh_channel_layout(&channel_id).await?;
            engine.set_channel_layout(&channel_id, threaded).await?;
            TeamAnswer::Done
        }
        TeamRequest::DeleteChannel { channel_id } => {
            engine.delete_channel(&channel_id).await?;
            TeamAnswer::Done
        }
        TeamRequest::LeaveChannel { channel_id } => left(engine.leave_channel(&channel_id).await?),
        TeamRequest::DeletedChannels { team_id } => {
            TeamAnswer::DeletedChannels(engine.deleted_channels(&team_id).await?)
        }
        TeamRequest::RestoreChannel { team_id, channel } => {
            engine.restore_channel(&team_id, &channel).await?;
            TeamAnswer::Done
        }
        TeamRequest::Settings { team_id } => {
            TeamAnswer::Settings(engine.team_settings(&team_id).await?)
        }
        TeamRequest::ChangeSetting { team_id, change } => {
            engine.change_team_setting(&team_id, change).await?;
            TeamAnswer::Done
        }
        TeamRequest::JoinCode { team_id, request } => {
            TeamAnswer::Code(engine.team_join_code(&team_id, request).await?)
        }
        TeamRequest::Tags { team_id } => {
            let (policy, tags) = engine.tags_to_manage(&team_id).await?;
            TeamAnswer::Tags(policy, tags)
        }
        TeamRequest::TagPeople { team_id, tag_id } => {
            TeamAnswer::TagPeople(engine.tag_members(&team_id, &tag_id).await?)
        }
        TeamRequest::ChangeTag { team_id, change } => {
            TeamAnswer::Tag(engine.change_tag(&team_id, &change).await?)
        }
    })
}

fn person(member: graph::Member) -> Option<TeamPerson> {
    let has = |role: &str| {
        member
            .roles
            .iter()
            .any(|own| own.eq_ignore_ascii_case(role))
    };
    let (owner, guest) = (has("owner"), has("guest"));
    Some(TeamPerson {
        user_id: member.user_id?,
        name: member.display_name.unwrap_or_default(),
        email: member.email,
        owner,
        guest,
    })
}

/// The demo's side of it, kept while it runs.
pub struct Demo {
    people: HashMap<String, Vec<TeamPerson>>,
    descriptions: HashMap<String, String>,
    privacy: HashMap<String, TeamPrivacy>,
    requests: Vec<JoinCandidate>,
    deleted: HashMap<String, Vec<DeletedChannel>>,
    settings: TeamSettings,
    codes: HashMap<String, String>,
    tags: Vec<(TeamTag, Vec<TagMember>)>,
    /// Teams archived here: whether they still are, and your rights before.
    archived: HashMap<String, (bool, TeamRights)>,
    joinable: Vec<JoinableTeam>,
    made: usize,
}

impl Demo {
    pub fn new(me: (&str, &str), others: &[(&str, &str)]) -> Self {
        let person = |(id, name): (&str, &str), owner: bool| TeamPerson {
            user_id: id.to_owned(),
            name: name.to_owned(),
            email: Some(format!(
                "{}@example.com",
                name.to_lowercase().replace(' ', ".")
            )),
            owner,
            guest: false,
        };
        let mut people = HashMap::new();
        for (team, owner) in [("demo-team-design", true), ("demo-team-platform", false)] {
            let mut members = vec![person(me, owner)];
            let rest = others.iter().enumerate();
            members.extend(rest.map(|(index, other)| person(*other, !owner && index == 0)));
            people.insert(team.to_owned(), members);
        }
        let joinable = |id: &str, name: &str, description: &str| JoinableTeam {
            group_id: id.to_owned(),
            name: name.to_owned(),
            description: description.to_owned(),
        };
        let tagged = others.iter().take(2).map(|(id, name)| TagMember {
            user_id: (*id).to_owned(),
            name: Some((*name).to_owned()),
        });
        let tag = TeamTag {
            tag_id: "demo-tag-reviewers".to_owned(),
            tag_name: "Reviewers".to_owned(),
            member_count: Some(2),
            version: Some(1),
        };
        Demo {
            people,
            descriptions: HashMap::new(),
            privacy: HashMap::new(),
            requests: vec![JoinCandidate {
                user_mri: "8:orgid:demo-noor".to_owned(),
                user_id: "demo-noor".to_owned(),
                name: "Noor Haddad".to_owned(),
                job_title: Some("Illustrator".to_owned()),
                location: None,
                sponsors: Vec::new(),
            }],
            deleted: HashMap::from([(
                "demo-team-design".to_owned(),
                vec![DeletedChannel {
                    id: "demo-ch-design-archive".to_owned(),
                    name: "Old logos".to_owned(),
                    channel_type: "standard".to_owned(),
                    deleted_at: Some(chrono::Utc::now() - chrono::Duration::days(6)),
                    substrate_group_id: None,
                }],
            )]),
            settings: TeamSettings {
                members: HashSet::from([
                    TeamPermission::CreateChannels,
                    TeamPermission::MentionTeam,
                    TeamPermission::MentionChannels,
                    TeamPermission::EditMessages,
                    TeamPermission::Giphy,
                ]),
                guests: HashSet::new(),
                giphy_rating: GiphyRating::Moderate,
            },
            codes: HashMap::new(),
            tags: vec![(tag, tagged.collect())],
            archived: HashMap::new(),
            joinable: vec![
                joinable("demo-join-books", "Book Club", "One book a month"),
                joinable("demo-join-climbing", "Climbing", "Tuesdays after work"),
            ],
            made: 0,
        }
    }

    pub fn answer(
        &mut self,
        store: &Store,
        request: TeamRequest,
    ) -> (Result<TeamAnswer, String>, bool) {
        let changes = request.changes_sidebar();
        let answer = self.change(store, request);
        if changes && answer.is_ok() {
            self.save_layout(store);
        }
        (answer.map_err(|error| error.to_string()), changes)
    }

    fn add_team(&mut self, store: &Store, name: &str) -> Result<String, store::Error> {
        self.made += 1;
        let id = format!("demo-team-made-{}", self.made);
        store.upsert_teams(&[TeamRecord {
            id: id.clone(),
            name: name.to_owned(),
        }])?;
        self.add_channel(store, &id, "General", ChannelPrivacy::Standard)?;
        let mine = self.people.get("demo-team-design");
        let me = mine.and_then(|all| all.first()).cloned();
        self.people.insert(id.clone(), me.into_iter().collect());
        Ok(id)
    }

    fn add_channel(
        &mut self,
        store: &Store,
        team_id: &str,
        name: &str,
        privacy: ChannelPrivacy,
    ) -> Result<(), store::Error> {
        self.made += 1;
        let kind = match privacy {
            ChannelPrivacy::Standard => "standard",
            ChannelPrivacy::Private => "private",
        };
        store.upsert_channels(&[ChannelRecord {
            id: format!("demo-ch-made-{}", self.made),
            team_id: team_id.to_owned(),
            name: name.to_owned(),
            membership_type: Some(kind.to_owned()),
            last_message_at: None,
            unread: false,
        }])
    }

    fn change(&mut self, store: &Store, request: TeamRequest) -> Result<TeamAnswer, store::Error> {
        let mut answer = TeamAnswer::Done;
        match request {
            TeamRequest::Create {
                name,
                description,
                privacy,
            } => {
                let id = self.add_team(store, &name)?;
                self.privacy.insert(id.clone(), privacy);
                self.descriptions.insert(id, description);
            }
            TeamRequest::Joinable(query) => {
                let query = query.unwrap_or_default().to_lowercase();
                let found = self.joinable.iter();
                let found = found.filter(|team| team.name.to_lowercase().contains(&query));
                answer = TeamAnswer::Joinable(found.cloned().collect());
            }
            TeamRequest::Join { group_id } => {
                if let Some(index) =
                    (self.joinable.iter()).position(|team| team.group_id == group_id)
                {
                    let team = self.joinable.remove(index);
                    self.add_team(store, &team.name)?;
                }
            }
            TeamRequest::JoinByCode(code) => {
                if code.trim().eq_ignore_ascii_case("demo123") {
                    self.add_team(store, "Joined by code")?;
                } else {
                    answer = TeamAnswer::WrongCode;
                }
            }
            TeamRequest::Change { team_id, change } => match change {
                TeamChange::Edit {
                    name,
                    description,
                    privacy,
                    ..
                } => {
                    if let Some(name) = name {
                        store.upsert_teams(&[TeamRecord {
                            id: team_id.clone(),
                            name,
                        }])?;
                    }
                    if let Some(privacy) = privacy {
                        self.privacy.insert(team_id.clone(), privacy);
                    }
                    if let Some(description) = description {
                        self.descriptions.insert(team_id, description);
                    }
                }
                TeamChange::Archive { .. } => {
                    let teams = store.sidebar()?.teams;
                    let team = teams.into_iter().find(|team| team.team.id == team_id);
                    let rights = team.map(|team| team.rights).unwrap_or_default();
                    self.archived.insert(team_id, (true, rights));
                }
                TeamChange::Restore => {
                    if let Some((archived, _)) = self.archived.get_mut(&team_id) {
                        *archived = false;
                    }
                }
                TeamChange::Delete => {
                    store.remove_team(&team_id)?;
                }
            },
            TeamRequest::Details { team_id } => {
                let privacy = self.privacy.get(&team_id).copied();
                answer = TeamAnswer::Details {
                    description: Some(self.descriptions.get(&team_id).cloned().unwrap_or_default()),
                    privacy: Some(privacy.unwrap_or(TeamPrivacy::Private)),
                };
            }
            TeamRequest::Picture { .. } => {}
            TeamRequest::Leave { team_id } => {
                store.remove_team(&team_id)?;
            }
            TeamRequest::Members { team_id } => {
                let members = self.people.get(&team_id).cloned();
                answer = TeamAnswer::Members(members.unwrap_or_default());
            }
            TeamRequest::AddMembers { team_id, user_ids } => {
                let known: HashMap<String, TeamPerson> = self
                    .people
                    .values()
                    .flatten()
                    .map(|person| (person.user_id.clone(), person.clone()))
                    .collect();
                let members = self.people.entry(team_id).or_default();
                let mut missing = 0;
                for id in user_ids {
                    let already = members.iter().any(|member| member.user_id == id);
                    match known.get(&id) {
                        Some(person) if !already => members.push(TeamPerson {
                            owner: false,
                            ..person.clone()
                        }),
                        Some(_) => {}
                        None => missing += 1,
                    }
                }
                answer = TeamAnswer::NotAdded(missing);
            }
            TeamRequest::ChangeMember {
                team_id,
                user_id,
                change,
            } => {
                let members = self.people.entry(team_id).or_default();
                let owners = members.iter().filter(|member| member.owner).count();
                let is_owner =
                    (members.iter()).any(|member| member.user_id == user_id && member.owner);
                if owners == 1 && is_owner && change != TeamMemberChange::MakeOwner {
                    return Ok(TeamAnswer::LastOwner);
                }
                match change {
                    TeamMemberChange::Remove => members.retain(|member| member.user_id != user_id),
                    role => {
                        for member in members.iter_mut().filter(|one| one.user_id == user_id) {
                            member.owner = role == TeamMemberChange::MakeOwner;
                        }
                    }
                }
            }
            TeamRequest::JoinRequests { team_id } => {
                let asked = if team_id == "demo-team-design" {
                    self.requests.clone()
                } else {
                    Vec::new()
                };
                answer = TeamAnswer::JoinRequests(asked);
            }
            TeamRequest::AnswerJoinRequest {
                team_id,
                user_mri,
                accept,
            } => {
                let found = (self.requests.iter()).position(|asked| asked.user_mri == user_mri);
                if let Some(index) = found {
                    let asked = self.requests.remove(index);
                    if accept {
                        self.people.entry(team_id).or_default().push(TeamPerson {
                            user_id: asked.user_id,
                            name: asked.name,
                            email: None,
                            owner: false,
                            guest: false,
                        });
                    }
                }
            }
            TeamRequest::CreateChannel {
                team_id,
                name,
                description,
                privacy,
            } => {
                self.add_channel(store, &team_id, &name, privacy)?;
                let id = format!("demo-ch-made-{}", self.made);
                self.descriptions.insert(id, description);
            }
            TeamRequest::ChannelDescription { channel_id } => {
                let text = self.descriptions.get(&channel_id).cloned();
                answer = TeamAnswer::Text(text.unwrap_or_default());
            }
            TeamRequest::EditChannel {
                channel_id,
                name,
                description,
            } => {
                if let Some(name) = name {
                    store.rename_channel(&channel_id, &name)?;
                }
                if let Some(description) = description {
                    self.descriptions.insert(channel_id, description);
                }
            }
            TeamRequest::ChannelLayout {
                channel_id,
                threaded,
            } => {
                let layout = layout(store, &self.archived, Some((&channel_id, threaded)))?;
                store.replace_team_layout(&layout)?;
            }
            TeamRequest::DeleteChannel { channel_id } => {
                if let Some(channel) = store.channel(&channel_id)? {
                    let deleted = self.deleted.entry(channel.team_id).or_default();
                    deleted.push(DeletedChannel {
                        id: channel.id,
                        name: channel.name,
                        channel_type: channel.membership_type.unwrap_or_default(),
                        deleted_at: Some(chrono::Utc::now()),
                        substrate_group_id: None,
                    });
                }
                store.remove_channel(&channel_id)?;
            }
            TeamRequest::LeaveChannel { channel_id } => {
                store.remove_channel(&channel_id)?;
            }
            TeamRequest::DeletedChannels { team_id } => {
                let deleted = self.deleted.get(&team_id).cloned();
                answer = TeamAnswer::DeletedChannels(deleted.unwrap_or_default());
            }
            TeamRequest::RestoreChannel { team_id, channel } => {
                if let Some(deleted) = self.deleted.get_mut(&team_id) {
                    deleted.retain(|one| one.id != channel.id);
                }
                store.upsert_channels(&[ChannelRecord {
                    id: channel.id,
                    team_id,
                    name: channel.name,
                    membership_type: Some(channel.channel_type),
                    last_message_at: None,
                    unread: false,
                }])?;
            }
            TeamRequest::Settings { .. } => answer = TeamAnswer::Settings(self.settings.clone()),
            TeamRequest::ChangeSetting { change, .. } => {
                let (granted, permission, on) = match change {
                    TeamSettingChange::GiphyRating(rating) => {
                        self.settings.giphy_rating = rating;
                        return Ok(answer);
                    }
                    TeamSettingChange::Members(permission, on) => {
                        (&mut self.settings.members, permission, on)
                    }
                    TeamSettingChange::Guests(permission, on) => {
                        (&mut self.settings.guests, permission, on)
                    }
                };
                if on {
                    granted.insert(permission);
                } else {
                    granted.remove(&permission);
                }
            }
            TeamRequest::JoinCode { team_id, request } => {
                match request {
                    JoinCodeRequest::Read => {}
                    JoinCodeRequest::New => {
                        self.made += 1;
                        self.codes
                            .insert(team_id.clone(), format!("demo{:03}", self.made));
                    }
                    JoinCodeRequest::Remove => {
                        self.codes.remove(&team_id);
                    }
                }
                answer = TeamAnswer::Code(self.codes.get(&team_id).cloned());
            }
            TeamRequest::Tags { .. } => {
                let mut tags = TeamTags::default();
                tags.tags = self.tags.iter().map(|(tag, _)| tag.clone()).collect();
                answer = TeamAnswer::Tags(TagPolicy::for_members(), tags);
            }
            TeamRequest::TagPeople { tag_id, .. } => {
                let tag = self.tags.iter().find(|(tag, _)| tag.tag_id == tag_id);
                answer = TeamAnswer::TagPeople(tag.map(|(_, all)| all.clone()).unwrap_or_default());
            }
            TeamRequest::ChangeTag { team_id, change } => {
                answer = TeamAnswer::Tag(self.change_tag(&team_id, change));
            }
        }
        Ok(answer)
    }

    fn change_tag(&mut self, team_id: &str, change: TagChange) -> TagOutcome {
        let team = self.people.get(team_id).cloned().unwrap_or_default();
        let tagged = |people: Vec<String>| {
            let named = people.into_iter().map(|id| TagMember {
                name: team
                    .iter()
                    .find(|person| person.user_id == id)
                    .map(|person| person.name.clone()),
                user_id: id,
            });
            named.collect::<Vec<_>>()
        };
        let taken = |tags: &[(TeamTag, Vec<TagMember>)], name: &str| {
            tags.iter()
                .any(|(tag, _)| tag.tag_name.eq_ignore_ascii_case(name))
        };
        match change {
            TagChange::Create { name, people } => {
                if taken(&self.tags, &name) {
                    return TagOutcome::NameTaken;
                }
                self.made += 1;
                let tag = TeamTag {
                    tag_id: format!("demo-tag-{}", self.made),
                    tag_name: name,
                    member_count: None,
                    version: Some(1),
                };
                self.tags.push((tag, tagged(people)));
            }
            TagChange::Rename { tag_id, name, .. } => {
                if taken(&self.tags, &name) {
                    return TagOutcome::NameTaken;
                }
                for (tag, _) in self.tags.iter_mut().filter(|(tag, _)| tag.tag_id == tag_id) {
                    tag.tag_name = name.clone();
                }
            }
            TagChange::Delete { tag_id } => self.tags.retain(|(tag, _)| tag.tag_id != tag_id),
            TagChange::AddPeople { tag_id, people, .. } => {
                let added = tagged(people);
                for (_, all) in self.tags.iter_mut().filter(|(tag, _)| tag.tag_id == tag_id) {
                    all.retain(|one| added.iter().all(|new| new.user_id != one.user_id));
                    all.extend(added.iter().cloned());
                }
            }
            TagChange::RemovePeople { tag_id, people } => {
                for (_, all) in self.tags.iter_mut().filter(|(tag, _)| tag.tag_id == tag_id) {
                    all.retain(|one| !people.contains(&one.user_id));
                }
            }
        }
        for (tag, people) in &mut self.tags {
            tag.member_count = u32::try_from(people.len()).ok();
        }
        TagOutcome::Done(None)
    }

    fn save_layout(&self, store: &Store) {
        let saved = layout(store, &self.archived, None)
            .and_then(|layout| store.replace_team_layout(&layout));
        if let Err(error) = saved {
            log::warn!("demo teams not saved: {error}");
        }
    }
}

/// The teams as they are in the store, made or joined ones as yours.
fn layout(
    store: &Store,
    archived: &HashMap<String, (bool, TeamRights)>,
    threaded: Option<(&str, bool)>,
) -> Result<Vec<TeamLayoutRecord>, store::Error> {
    let teams = store.sidebar()?.teams.into_iter().map(|team| {
        let made = team.team.id.starts_with("demo-team-made");
        let mut rights = team.rights;
        if made {
            rights = TeamRights {
                owner: true,
                add_channel: true,
                add_private_channel: true,
                edit_channel: true,
                delete_channel: true,
                leave: true,
                add_workflow: false,
            };
        }
        let mut lock = None;
        if let Some((still, before)) = archived.get(&team.team.id) {
            rights = *before;
            if *still {
                // All that Teams says of an archived team: its owner can leave.
                lock = Some(ChannelLock::TeamArchived);
                rights = TeamRights {
                    leave: before.owner,
                    ..TeamRights::default()
                };
            }
        }
        let channels = team.channels.iter().map(|channel| {
            let private = channel.membership_type.as_deref() == Some("private");
            ChannelLayoutRecord {
                channel_id: channel.id.clone(),
                general: channel.name == "General",
                hidden: team.hidden_channel_ids.contains(&channel.id),
                tabs: Vec::new(),
                notifications: team.channel_notifications(&channel.id),
                substrate_group_id: None,
                threaded: match threaded {
                    Some((id, threaded)) if id == channel.id => threaded,
                    _ => team.threaded_channel_ids.contains(&channel.id),
                },
                external_members: false,
                access: store::ChannelAccess {
                    can_leave: private,
                    post_lock: lock,
                    reply_lock: lock,
                },
            }
        });
        TeamLayoutRecord {
            channels: channels.collect(),
            team_id: team.team.id,
            copy_blocked: false,
            hidden: team.hidden,
            rights,
        }
    });
    Ok(teams.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEAM: &str = "demo-team-design";

    fn demo() -> (Demo, Store) {
        let store = Store::open_in_memory().unwrap();
        let mut demo = Demo::new(("me", "Sam Sample"), &[("priya", "Priya"), ("mei", "Mei")]);
        store
            .upsert_teams(&[TeamRecord {
                id: TEAM.to_owned(),
                name: "Design".to_owned(),
            }])
            .unwrap();
        demo.add_channel(&store, TEAM, "General", ChannelPrivacy::Standard)
            .unwrap();
        (demo, store)
    }

    fn channels(store: &Store, team: &str) -> Vec<String> {
        let teams = store.sidebar().unwrap().teams;
        let team = teams.into_iter().find(|one| one.team.id == team).unwrap();
        team.channels.into_iter().map(|one| one.name).collect()
    }

    #[test]
    fn a_deleted_channel_can_be_restored() {
        let (mut demo, store) = demo();
        let create = TeamRequest::CreateChannel {
            team_id: TEAM.to_owned(),
            name: "Icons".to_owned(),
            description: String::new(),
            privacy: ChannelPrivacy::Standard,
        };
        assert!(demo.answer(&store, create).1);
        assert_eq!(channels(&store, TEAM), ["General", "Icons"]);
        let teams = store.sidebar().unwrap().teams;
        let id = teams[0].channels[1].id.clone();
        let delete = TeamRequest::DeleteChannel {
            channel_id: id.clone(),
        };
        demo.answer(&store, delete).0.unwrap();
        assert_eq!(channels(&store, TEAM), ["General"]);
        let list = TeamRequest::DeletedChannels {
            team_id: TEAM.to_owned(),
        };
        let (Ok(TeamAnswer::DeletedChannels(deleted)), false) = demo.answer(&store, list) else {
            panic!("no deleted channels");
        };
        let channel = deleted.into_iter().find(|one| one.id == id).unwrap();
        let restore = TeamRequest::RestoreChannel {
            team_id: TEAM.to_owned(),
            channel,
        };
        demo.answer(&store, restore).0.unwrap();
        assert_eq!(channels(&store, TEAM), ["General", "Icons"]);
    }

    #[test]
    fn the_last_owner_stays_owner() {
        let (mut demo, store) = demo();
        let mut change = |user: &str, change| {
            let request = TeamRequest::ChangeMember {
                team_id: TEAM.to_owned(),
                user_id: user.to_owned(),
                change,
            };
            demo.answer(&store, request).0.unwrap()
        };
        let refused = change("me", TeamMemberChange::MakeMember);
        assert!(matches!(refused, TeamAnswer::LastOwner));
        change("priya", TeamMemberChange::MakeOwner);
        let taken = change("me", TeamMemberChange::MakeMember);
        assert!(matches!(taken, TeamAnswer::Done));
    }

    #[test]
    fn an_archived_team_is_locked_and_a_layout_is_kept() {
        let (mut demo, store) = demo();
        let id = store.sidebar().unwrap().teams[0].channels[0].id.clone();
        let layout = TeamRequest::ChannelLayout {
            channel_id: id.clone(),
            threaded: true,
        };
        assert_eq!(layout.redraws().as_deref(), Some(id.as_str()));
        demo.answer(&store, layout).0.unwrap();
        let archive = TeamRequest::Change {
            team_id: TEAM.to_owned(),
            change: TeamChange::Archive {
                read_only_site: false,
            },
        };
        demo.answer(&store, archive).0.unwrap();
        assert!(store.channel_threaded(&id).unwrap());
        let team = store.sidebar().unwrap().teams.remove(0);
        assert_eq!(
            team.channel_access(&id).post_lock,
            Some(ChannelLock::TeamArchived)
        );
    }

    #[test]
    fn graph_roles_make_owners_and_guests() {
        let member = |roles: &[&str]| graph::Member {
            id: None,
            user_id: Some("u".to_owned()),
            tenant_id: None,
            display_name: Some("Ana".to_owned()),
            email: None,
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        };
        assert!(person(member(&["owner"])).unwrap().owner);
        assert!(person(member(&["guest"])).unwrap().guest);
        let plain = person(member(&[])).unwrap();
        assert!(!plain.owner && !plain.guest);
    }
}
