//! 义务图端口的内存假实现：只证明端口语义（重放、冲突、无效图不落地），不模拟 SQL。

use std::collections::HashMap;
use std::sync::Mutex;

use auction_domain::ConsignmentContractId;
use auction_domain::consignment::{ConsignmentObligationGraph, validate_consignment_graph};
use uuid::Uuid;

use super::{ConsignmentGraphStore, StoredConsignmentGraph};
use crate::ports::consignment::errors::{ConsignmentError, ConsignmentFuture};

/// 以合同 ID 为键保存整图；写入前先校验，校验失败不落地。
#[derive(Default)]
pub(crate) struct MemoryGraphStore {
    state: Mutex<GraphState>,
}

/// 合同与来源命令一一对应（`c5_contract_origin_uq`）：同一来源命令不能登记第二份合同。
#[derive(Default)]
struct GraphState {
    graphs: HashMap<ConsignmentContractId, ConsignmentObligationGraph>,
    origins: HashMap<Uuid, ConsignmentContractId>,
}

impl MemoryGraphStore {
    pub(crate) fn len(&self) -> usize {
        self.state.lock().map_or(0, |state| state.graphs.len())
    }
}

impl ConsignmentGraphStore for MemoryGraphStore {
    fn write_graph(
        &self,
        graph: ConsignmentObligationGraph,
    ) -> ConsignmentFuture<'_, StoredConsignmentGraph> {
        Box::pin(async move {
            // 无效图是内部构造错误：失败关闭，不写任何行。
            if validate_consignment_graph(&graph).is_err() {
                return Err(ConsignmentError::InvalidDepositRequest);
            }
            let core = graph.contract.core();
            let contract_id = core.contract_id;
            let origin_command_id = core.origin_command_id.as_uuid();
            let obligation_ids = graph.obligations.iter().map(|item| item.id).collect();
            let Ok(mut state) = self.state.lock() else {
                return Err(ConsignmentError::Unavailable);
            };
            // 与真实唯一约束同序：来源命令已绑到另一份合同时按命令身份冲突失败关闭。
            if state.origins.get(&origin_command_id).is_some_and(|bound| *bound != contract_id) {
                return Err(ConsignmentError::CommandIdConflict);
            }
            match state.graphs.get(&contract_id) {
                Some(existing) if *existing == graph => {
                    Ok(StoredConsignmentGraph { contract_id, obligation_ids, replayed: true })
                }
                Some(_) => Err(ConsignmentError::CommandIdConflict),
                None => {
                    state.graphs.insert(contract_id, graph);
                    state.origins.insert(origin_command_id, contract_id);
                    Ok(StoredConsignmentGraph { contract_id, obligation_ids, replayed: false })
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;

    use auction_domain::consignment::{
        ConsignmentContract, ConsignmentContractCore, WithdrawalTerms,
        build_consignment_obligations,
    };
    use auction_domain::{
        CommandId, ConsignmentContractId, SettlementAmount, SettlementWorld, UserId,
    };
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::MemoryGraphStore;
    use crate::ports::consignment::contract::ConsignmentGraphStore;
    use crate::ports::consignment::errors::ConsignmentError;

    /// 只轮询立即就绪的假端口，不引入额外异步运行时依赖。
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let mut future = Box::pin(future);
        // 假端口只返回立即就绪的 future；出现挂起说明测试前提被破坏，直接失败而不是忙等挂死。
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => panic!("假端口的 future 不应挂起"),
        }
    }

    fn withdrawal(contract_id: ConsignmentContractId, eid: &str) -> ConsignmentContract {
        ConsignmentContract::Withdrawal {
            core: ConsignmentContractCore {
                contract_id,
                origin_command_id: CommandId::new(),
                listing_id: Uuid::new_v4(),
                position_id: Uuid::new_v4(),
                generation: 1,
                custody_equipment_id: Uuid::new_v4(),
                world: SettlementWorld::Main,
                canonical_eid: eid.to_owned(),
                season_window_id: None,
                seller_user_id: UserId::new(),
                frozen_seller_identity: "Seller".to_owned(),
                created_at: Timestamp::now(),
            },
            terms: WithdrawalTerms { intent_id: None, predecessor_contract_id: None },
        }
    }

    #[test]
    fn graph_write_replays_same_terms_and_conflicts_on_different_terms() {
        let store = MemoryGraphStore::default();
        let contract_id = ConsignmentContractId::new();
        let first = build_consignment_obligations(&withdrawal(contract_id, "1")).unwrap();
        let stored = block_on(store.write_graph(first.clone())).unwrap();
        assert!(!stored.replayed);
        let replay = block_on(store.write_graph(first)).unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.obligation_ids, stored.obligation_ids);

        // 同合同 ID、不同条款：冲突，且不覆盖既有图。
        let different = build_consignment_obligations(&withdrawal(contract_id, "2")).unwrap();
        assert_eq!(
            block_on(store.write_graph(different)),
            Err(ConsignmentError::CommandIdConflict)
        );
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn invalid_graph_is_rejected_without_writing() {
        let store = MemoryGraphStore::default();
        let mut graph =
            build_consignment_obligations(&withdrawal(ConsignmentContractId::new(), "1")).unwrap();
        graph.obligations[0].amount = SettlementAmount::new(1).unwrap();
        assert_eq!(
            block_on(store.write_graph(graph)),
            Err(ConsignmentError::InvalidDepositRequest)
        );
        assert_eq!(store.len(), 0);
    }
}
