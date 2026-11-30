mod guard;
mod handoff;
use guard::{release_db_kind, same_equipment_set, same_user_set};

                // 系统自动解除只能由当前重检领取代行；Admin 解除没有领取围栏。
                match input.recheck {
                    Some(fence) => {
                        if !super::recheck::recheck_lease_held(
                            tx.connection(),
                            input.quarantine_id,
                            fence,
                        )
                        .await?
                        {
                            return Err(ConsignmentError::LeaseLost.into());
                        }
                    }
                    None if input.auto_binding.is_some() => {
                        return Err(ConsignmentError::LeaseLost.into());
                    }
                    None => {}
                }