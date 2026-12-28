import { Check, Copy } from "lucide-react";
import { useEffect, useState } from "react";

import { Button } from "./button";
import { toast } from "./toast";

type CopyButtonProps = {
  text: string;
  /** What is copied, for screen readers, such as "Copy invite". */
  label: string;
  /** Replaces the browser clipboard; the desktop app passes Tauri's. */
  write?: (text: string) => Promise<void>;
};

export function CopyButton({
  text,
  label,
  write = (value) => navigator.clipboard.writeText(value),
}: CopyButtonProps) {
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);

  async function copy() {
    try {
      await write(text);
      setCopied(true);
    } catch {
      // Denied, or no clipboard at all because the page is not a secure context.
      toast.error("Could not copy. Select the text and copy it by hand.");
    }
  }

  return (
    <>
      <Button variant="ghost" size="icon" aria-label={label} onClick={() => void copy()}>
        {copied ? <Check className="text-success" /> : <Copy />}
      </Button>
      <span role="status" className="sr-only">
        {copied && "Copied"}
      </span>
    </>
  );
}
