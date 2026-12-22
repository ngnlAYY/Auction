// 用户命令的实体围栏键；用户页与改名回滚页共用，不随任一页面的代码加载。

/** 改名回滚和用户页的动作共用用户的实体围栏。 */
export function userCommandEntity(userId: string): string {
  return `user:${userId}`;
}
