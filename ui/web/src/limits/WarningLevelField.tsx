import type { ComponentProps } from "react";

import { isWholeNumber, WholeNumberField } from "./WholeNumberField";

const MIN = 1;
const MAX = 99;

/** Whether the text is a level at which a monthly limit can warn, in percent of it. */
export const isWarningLevel = (text: string) => isWholeNumber(text, MIN, MAX);

type WarningLevelFieldProps = Omit<ComponentProps<typeof WholeNumberField>, "label" | "min" | "max">;

export const WarningLevelField = (props: WarningLevelFieldProps) => (
  <WholeNumberField label="Warning level, percent" min={MIN} max={MAX} {...props} />
);
