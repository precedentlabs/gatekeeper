/** The sum of `rows` in each of `fields`; all zero without rows. */
export function sumFields<F extends string>(rows: Record<F, number>[], fields: readonly F[]) {
  const total = Object.fromEntries(fields.map((field) => [field, 0])) as Record<F, number>;
  for (const row of rows) for (const field of fields) total[field] += row[field];
  return total;
}
