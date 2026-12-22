// 首次部署的页面内草稿与字段元数据；保留原始数字输入，不持久化或格式化凭据。

import { DEFAULT_SETUP_SCHEDULE, type SetupDatabaseRequest } from "@auction/contracts/setup";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";

/** 字段顺序同时决定渲染、错误摘要和首个错误焦点的顺序。 */
export type SetupField =
  | "database_host"
  | "database_port"
  | "database_username"
  | "database_password"
  | "database_name"
  | "admin_actor"
  | "admin_secret"
  | "admin_confirmation"
  | "public_origin"
  | "admin_origin"
  | "public_listener_port"
  | "admin_listener_port"
  | "schedule_timezone"
  | "schedule_preview_day"
  | "schedule_preview_time"
  | "schedule_open_day"
  | "schedule_open_time"
  | "schedule_end_day"
  | "schedule_end_time"
  | "start_price"
  | "log_filter"
  | "worker_concurrency"
  | "worker_poll"
  | "realtime_poll";

/** 合并部署确认快照包含的目标字段。 */
export const SETUP_FIELD_DATABASE_TARGET: readonly SetupField[] = [
  "database_host",
  "database_port",
  "database_name",
];

/** 数据库连接输入的渲染与校验顺序。 */
export const SETUP_FIELD_DATABASE: readonly SetupField[] = [
  "database_host",
  "database_port",
  "database_username",
  "database_password",
  "database_name",
];

/** 管理员账号与两处密钥确认字段。 */
export const SETUP_FIELD_ADMIN: readonly SetupField[] = [
  "admin_actor",
  "admin_secret",
  "admin_confirmation",
];

/** 站点 Origin 与起拍价等基础字段。 */
export const SETUP_FIELD_BASIC: readonly SetupField[] = [
  "public_origin",
  "admin_origin",
  "start_price",
];

/** Public 与 Admin 的回环监听端口。 */
export const SETUP_FIELD_LISTENER: readonly SetupField[] = [
  "public_listener_port",
  "admin_listener_port",
];

/** 本地周排期的时区、预览与开拍/结束时间字段。 */
export const SETUP_FIELD_SCHEDULE: readonly SetupField[] = [
  "schedule_timezone",
  "schedule_preview_day",
  "schedule_preview_time",
  "schedule_open_day",
  "schedule_open_time",
  "schedule_end_day",
  "schedule_end_time",
];

/** 星期选项的线上值与对应译文键；顺序即渲染顺序。 */
export const SETUP_FIELD_WEEKDAYS: readonly (readonly [string, string])[] = [
  ["Monday", "common-day-monday"],
  ["Tuesday", "common-day-tuesday"],
  ["Wednesday", "common-day-wednesday"],
  ["Thursday", "common-day-thursday"],
  ["Friday", "common-day-friday"],
  ["Saturday", "common-day-saturday"],
  ["Sunday", "common-day-sunday"],
];

/** 默认折叠的性能与日志字段。 */
export const SETUP_FIELD_ADVANCED: readonly SetupField[] = [
  "log_filter",
  "worker_concurrency",
  "worker_poll",
  "realtime_poll",
];

/** 全部字段；顺序就是渲染、错误摘要和首个错误焦点的顺序。 */
export const SETUP_FIELDS: readonly SetupField[] = [
  ...SETUP_FIELD_DATABASE,
  ...SETUP_FIELD_ADMIN,
  ...SETUP_FIELD_BASIC,
  ...SETUP_FIELD_LISTENER,
  ...SETUP_FIELD_SCHEDULE,
  ...SETUP_FIELD_ADVANCED,
];

/** 单个字段的控件与默认值元数据。 */
interface SetupFieldSpec {
  /** 控件 ID，同时是标签的译文键。 */
  readonly id: string;
  /** 配置 owner 的 UTF-8 字节上限；星期与时间按固定取值长度。 */
  readonly maximumBytes?: number;
  /** 数字字段的下界、上界与步长。 */
  readonly bounds?: readonly [minimum: number, maximum: number, step: number];
  /** 输入类型；省略时数字字段为 `number`，其余为 `text`。 */
  readonly type?: "password" | "url" | "time";
  /** 自动填充提示；省略时关闭。 */
  readonly autocomplete?: "username" | "new-password";
  /** 草稿初值；省略时为空。 */
  readonly initial?: string;
}

const PORT_BOUNDS = [1, 65_535, 1] as const;

// 排期初值与首次 wire 的兼容默认值一致，恢复进阶参数不触碰这些值。
const SETUP_FIELD_SPEC: Readonly<Record<SetupField, SetupFieldSpec>> = {
  database_host: { id: "setup-database-host", maximumBytes: 253, initial: "127.0.0.1" },
  database_port: { id: "setup-database-port", bounds: PORT_BOUNDS, initial: "5432" },
  database_username: { id: "setup-database-username", maximumBytes: 128 },
  database_password: {
    id: "setup-database-password",
    maximumBytes: 4_096,
    type: "password",
    autocomplete: "new-password",
  },
  database_name: { id: "setup-database-name", maximumBytes: 128, initial: "auction" },
  admin_actor: { id: "setup-admin-actor", maximumBytes: 128, autocomplete: "username" },
  admin_secret: {
    id: "setup-admin-secret",
    maximumBytes: 512,
    type: "password",
    autocomplete: "new-password",
  },
  admin_confirmation: {
    id: "setup-admin-confirmation",
    maximumBytes: 512,
    type: "password",
    autocomplete: "new-password",
  },
  public_origin: { id: "setup-public-origin", type: "url" },
  admin_origin: { id: "setup-admin-origin", type: "url" },
  public_listener_port: { id: "setup-public-listener-port", bounds: PORT_BOUNDS, initial: "8090" },
  admin_listener_port: { id: "setup-admin-listener-port", bounds: PORT_BOUNDS, initial: "8091" },
  schedule_timezone: {
    id: "setup-schedule-timezone",
    maximumBytes: 128,
    initial: DEFAULT_SETUP_SCHEDULE.timezone,
  },
  schedule_preview_day: {
    id: "setup-schedule-preview-day",
    maximumBytes: 9,
    initial: DEFAULT_SETUP_SCHEDULE.preview_day,
  },
  schedule_preview_time: {
    id: "setup-schedule-preview-time",
    maximumBytes: 5,
    type: "time",
    initial: DEFAULT_SETUP_SCHEDULE.preview_time,
  },
  schedule_open_day: {
    id: "setup-schedule-open-day",
    maximumBytes: 9,
    initial: DEFAULT_SETUP_SCHEDULE.open_day,
  },
  schedule_open_time: {
    id: "setup-schedule-open-time",
    maximumBytes: 5,
    type: "time",
    initial: DEFAULT_SETUP_SCHEDULE.open_time,
  },
  schedule_end_day: {
    id: "setup-schedule-end-day",
    maximumBytes: 9,
    initial: DEFAULT_SETUP_SCHEDULE.nominal_end_day,
  },
  schedule_end_time: {
    id: "setup-schedule-end-time",
    maximumBytes: 5,
    type: "time",
    initial: DEFAULT_SETUP_SCHEDULE.nominal_end_time,
  },
  start_price: { id: "setup-start-price", bounds: [1_000, 1_000_000_000, 1_000], initial: "1000" },
  log_filter: { id: "setup-log-filter", maximumBytes: 256, initial: "info,auction=debug" },
  worker_concurrency: { id: "setup-worker-concurrency", bounds: [1, 8, 1], initial: "4" },
  worker_poll: { id: "setup-worker-poll", bounds: [11, 300, 1], initial: "15" },
  realtime_poll: { id: "setup-realtime-poll", bounds: [100, 5_000, 1], initial: "250" },
};

/** 控件 ID 复用既有标签键，辅助文案固定使用 `-help` 后缀。 */
export function setupFieldId(field: SetupField): string {
  return SETUP_FIELD_SPEC[field].id;
}

/** 数字输入的上下界与步长；不是数字字段时返回 `null`。 */
export function setupFieldNumberBounds(
  field: SetupField,
): readonly [minimum: number, maximum: number, step: number] | null {
  return SETUP_FIELD_SPEC[field].bounds ?? null;
}

/** 与配置 owner 的 UTF-8 字节上限对齐；HTML maxlength 仅作宽松输入辅助。 */
export function setupFieldMaximumBytes(field: SetupField): number | null {
  return SETUP_FIELD_SPEC[field].maximumBytes ?? null;
}

/** 控件的 HTML `type`；密码字段在揭示时由调用方改为文本。 */
export function setupFieldInputType(
  field: SetupField,
): "password" | "url" | "time" | "number" | "text" {
  const spec = SETUP_FIELD_SPEC[field];
  return spec.type ?? (spec.bounds === undefined ? "text" : "number");
}

/** 浏览器自动填充提示；数据库密码与管理员密钥都按新密码处理。 */
export function setupFieldAutocomplete(field: SetupField): "username" | "new-password" | "off" {
  return SETUP_FIELD_SPEC[field].autocomplete ?? "off";
}

/** 星期字段使用固定下拉选项，不交给自由文本输入。 */
export function setupFieldIsWeekday(field: SetupField): boolean {
  return (
    field === "schedule_preview_day" ||
    field === "schedule_open_day" ||
    field === "schedule_end_day"
  );
}

/** 排期时间字段使用时间输入与 60 秒步长。 */
export function setupFieldIsScheduleTime(field: SetupField): boolean {
  return (
    field === "schedule_preview_time" ||
    field === "schedule_open_time" ||
    field === "schedule_end_time"
  );
}

/** 联动字段修改时一并清除旧错误，避免密码、Origin、端口或排期顺序提示过期。 */
export function setupFieldRelated(field: SetupField, other: SetupField): boolean {
  return (
    field === other ||
    ((field === "admin_secret" || field === "admin_confirmation") &&
      (other === "admin_secret" || other === "admin_confirmation")) ||
    ((field === "public_origin" || field === "admin_origin") &&
      (other === "public_origin" || other === "admin_origin")) ||
    (SETUP_FIELD_LISTENER.includes(field) && SETUP_FIELD_LISTENER.includes(other)) ||
    (SETUP_FIELD_SCHEDULE.includes(field) && SETUP_FIELD_SCHEDULE.includes(other))
  );
}

/** 合并部署初始化确认只包含数据库地址和库名。 */
export interface DatabaseTarget {
  readonly host: string;
  readonly port: number;
  readonly name: string;
}

/** 确认快照与待提交的数据库输入是否指向同一目标。 */
export function databaseTargetMatches(
  target: DatabaseTarget,
  database: SetupDatabaseRequest,
): boolean {
  return (
    target.host === database.host && target.port === database.port && target.name === database.name
  );
}

/** 比较两个确认快照：两个 `null` 都表示未确认，视为相等；恰有一方为 `null` 或三元组不同则为 `false`。 */
export function databaseTargetsEqual(
  left: DatabaseTarget | null,
  right: DatabaseTarget | null,
): boolean {
  return (
    left === right ||
    (left !== null &&
      right !== null &&
      left.host === right.host &&
      left.port === right.port &&
      left.name === right.name)
  );
}

/** 固定字段集的草稿；整份草稿和字段值含密码，只在当前设置会话内存中使用，不得记录、持久化或输出调试信息。 */
export interface SetupDraft {
  readonly values: Readonly<Record<SetupField, string>>;
  readonly metricsEnabled: boolean;
  readonly scheduleEnabled: boolean;
  readonly confirmedDatabaseTarget: DatabaseTarget | null;
}

/** 创建本次设置会话的默认草稿，并为管理员账号生成一对随机密钥。 */
export function createSetupDraft(): SetupDraft {
  // 元数据表是覆盖全部字段的 `Record`，按它的条目生成的对象同样覆盖全部字段。
  const values = Object.fromEntries(
    Object.entries(SETUP_FIELD_SPEC).map(([field, spec]) => [field, spec.initial ?? ""]),
  ) as Record<SetupField, string>;
  return setupDraftGenerateAdminSecret({
    values,
    metricsEnabled: true,
    scheduleEnabled: false,
    confirmedDatabaseTarget: null,
  });
}

/** 读取字段的原始输入文本；数字也保持在用户输入时的表示。 */
export function setupDraftValue(draft: SetupDraft, field: SetupField): string {
  return draft.values[field];
}

/** 写回单个字段；数据库目标变化时立即撤销旧确认。 */
export function setupDraftSet(draft: SetupDraft, field: SetupField, value: string): SetupDraft {
  const previous = draft.values[field];
  // 授权只绑定到当时的目标。改后再改回也必须重新勾选。
  const confirmedDatabaseTarget =
    SETUP_FIELD_DATABASE_TARGET.includes(field) && previous !== value
      ? null
      : draft.confirmedDatabaseTarget;
  return {
    ...draft,
    values: { ...draft.values, [field]: value },
    confirmedDatabaseTarget,
  };
}

/** 两个独立 v4 UUID 共含 244 位随机熵；使用既有系统/浏览器安全随机源，不降级。 */
export function setupDraftGenerateAdminSecret(draft: SetupDraft): SetupDraft {
  const secret = `${createUuidV4().replaceAll("-", "")}${createUuidV4().replaceAll("-", "")}`;
  const withSecret = setupDraftSet(draft, "admin_secret", secret);
  return setupDraftSet(withSecret, "admin_confirmation", secret);
}

/** 只恢复性能与日志草稿；凭据、站点、监听端口和业务开关不受影响。 */
export function setupDraftResetAdvanced(draft: SetupDraft): SetupDraft {
  const defaults = createSetupDraft();
  let reset = draft;
  for (const field of SETUP_FIELD_ADVANCED) {
    reset = setupDraftSet(reset, field, setupDraftValue(defaults, field));
  }
  return reset;
}

/** 结束当前设置会话时清空所有密码和已确认的目标。 */
export function setupDraftClearPasswords(draft: SetupDraft): SetupDraft {
  return {
    ...draft,
    values: {
      ...draft.values,
      database_password: "",
      admin_secret: "",
      admin_confirmation: "",
    },
    confirmedDatabaseTarget: null,
  };
}
