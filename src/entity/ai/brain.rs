use super::path::PlatformAction;
use crate::game::{EntityId, Vec2, WorldStep};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BrainKind {
    HostileMonster,
    PassiveCritter,
    Villager,
    HostileNpc,
    Stationary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BrainState {
    Idle,
    Wander,
    Alert,
    Chase,
    Attack,
    Flee,
    ReturnHome,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrainProfile {
    pub sight_radius: f32,
    pub hearing_radius: f32,
    pub attack_range: f32,
    pub forget_after_steps: u64,
    pub path_refresh_steps: u64,
    pub wander_change_steps: u64,
}

impl Default for BrainProfile {
    fn default() -> Self {
        Self {
            sight_radius: 28.0,
            hearing_radius: 8.0,
            attack_range: 1.75,
            forget_after_steps: 180,
            path_refresh_steps: 15,
            wander_change_steps: 120,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AiTarget {
    pub entity_id: EntityId,
    pub position: Vec2<f32>,
    pub velocity: Vec2<f32>,
    pub visible: bool,
    pub hostile: bool,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AiIntent {
    pub move_direction: i8,
    pub run: bool,
    pub jump: bool,
    pub drop: bool,
    pub attack: bool,
    pub target: Option<EntityId>,
}

#[derive(Debug, Clone)]
pub struct EntityBrain {
    pub kind: BrainKind,
    pub state: BrainState,
    pub profile: BrainProfile,
    pub home: Vec2<f32>,
    pub target: Option<EntityId>,
    pub last_seen_position: Option<Vec2<f32>>,
    pub last_seen_step: WorldStep,
    pub next_path_step: WorldStep,
    pub next_wander_step: WorldStep,
    pub wander_direction: i8,
    pub cached_path_action: Option<PlatformAction>,
}

impl EntityBrain {
    pub fn new(kind: BrainKind, home: Vec2<f32>, profile: BrainProfile) -> Self {
        Self {
            kind,
            state: BrainState::Idle,
            profile,
            home,
            target: None,
            last_seen_position: None,
            last_seen_step: WorldStep(0),
            next_path_step: WorldStep(0),
            next_wander_step: WorldStep(0),
            wander_direction: 1,
            cached_path_action: None,
        }
    }

    pub fn decide(
        &mut self,
        step: WorldStep,
        position: Vec2<f32>,
        target: Option<AiTarget>,
        path_action: Option<PlatformAction>,
        deterministic_coin: bool,
    ) -> AiIntent {
        if matches!(self.kind, BrainKind::Stationary) {
            self.state = BrainState::Idle;
            return AiIntent::default();
        }

        if let Some(target) = target {
            let dx = target.position.x - position.x;
            let dy = target.position.y - position.y;
            let distance = (dx * dx + dy * dy).sqrt();
            if target.visible {
                self.target = Some(target.entity_id);
                self.last_seen_position = Some(target.position);
                self.last_seen_step = step;
            }
            match self.kind {
                BrainKind::PassiveCritter if distance <= self.profile.hearing_radius => {
                    self.state = BrainState::Flee;
                    return AiIntent {
                        move_direction: if dx >= 0.0 { -1 } else { 1 },
                        run: true,
                        jump: matches!(path_action, Some(PlatformAction::Jump(_))),
                        drop: matches!(path_action, Some(PlatformAction::Drop(_))),
                        attack: false,
                        target: Some(target.entity_id),
                    };
                }
                BrainKind::HostileMonster | BrainKind::HostileNpc if target.hostile => {
                    let remembered = step.0.saturating_sub(self.last_seen_step.0)
                        <= self.profile.forget_after_steps;
                    if target.visible || remembered {
                        if distance <= self.profile.attack_range && target.visible {
                            self.state = BrainState::Attack;
                            return AiIntent {
                                attack: true,
                                target: Some(target.entity_id),
                                ..AiIntent::default()
                            };
                        }
                        self.state = BrainState::Chase;
                        return movement_intent(path_action, dx, dy, Some(target.entity_id), true);
                    }
                }
                BrainKind::Villager if target.hostile && distance <= self.profile.hearing_radius => {
                    self.state = BrainState::Flee;
                    return AiIntent {
                        move_direction: if dx >= 0.0 { -1 } else { 1 },
                        run: true,
                        jump: dy > 1.0,
                        target: Some(target.entity_id),
                        ..AiIntent::default()
                    };
                }
                _ => {}
            }
        }

        self.target = None;
        if step.0 >= self.next_wander_step.0 {
            self.wander_direction = if deterministic_coin { 1 } else { -1 };
            self.next_wander_step = WorldStep(step.0.saturating_add(self.profile.wander_change_steps));
        }
        self.state = BrainState::Wander;
        AiIntent {
            move_direction: self.wander_direction,
            run: false,
            jump: matches!(path_action, Some(PlatformAction::Jump(_))),
            drop: false,
            attack: false,
            target: None,
        }
    }
}

fn movement_intent(
    action: Option<PlatformAction>,
    dx: f32,
    dy: f32,
    target: Option<EntityId>,
    run: bool,
) -> AiIntent {
    match action {
        Some(PlatformAction::Walk(direction)) => AiIntent {
            move_direction: direction,
            run,
            target,
            ..AiIntent::default()
        },
        Some(PlatformAction::Jump(direction)) => AiIntent {
            move_direction: if direction == 0 { if dx >= 0.0 { 1 } else { -1 } } else { direction },
            run,
            jump: true,
            target,
            ..AiIntent::default()
        },
        Some(PlatformAction::Drop(direction)) => AiIntent {
            move_direction: direction,
            run,
            drop: true,
            target,
            ..AiIntent::default()
        },
        Some(PlatformAction::Hold) => AiIntent { target, ..AiIntent::default() },
        None => AiIntent {
            move_direction: if dx >= 0.0 { 1 } else { -1 },
            run,
            jump: dy > 1.5,
            target,
            ..AiIntent::default()
        },
    }
}
