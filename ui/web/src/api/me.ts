import type { Me, MonthlyLimit, MyModel, UserKey } from "@gatekeeper/shared/api";

import { useGet } from "./query";
import { type Range, useReport } from "./usage";

export const useMe = () => useGet<Me>("me");

/** Current use and open windows change without a write, so this one is polled. */
export const useMyModels = () => useGet<MyModel[]>("me/models", 10_000);

/** Use grows and months end without a write, so this one is polled. A service admin has no limits. */
export const useMyBudgets = () => useGet<MonthlyLimit[]>("me/budgets", 60_000);

export const useMyKeys = () => useGet<UserKey[]>("me/keys");

export const useMyUsage = (range: Range) => useReport("me/usage", range);
