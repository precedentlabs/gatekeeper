import type { Me, MyModel, UsageBucket, UsageQuery, UserKey } from "@gatekeeper/shared/api";

import { useGet } from "./query";
import { usageParams } from "./usage";

export const useMe = () => useGet<Me>("me");

export const useMyModels = () => useGet<MyModel[]>("me/models");

export const useMyKeys = () => useGet<UserKey[]>("me/keys");

export const useMyUsage = (query: UsageQuery) =>
  useGet<UsageBucket[]>(`me/usage?${usageParams(query)}`);
