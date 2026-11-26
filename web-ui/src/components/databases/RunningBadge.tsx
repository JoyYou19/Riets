import Badge from "../ui/Badge";

export default function RunningBadge({ running }: { running: boolean }) {
  return (
    <Badge tone={running ? "green" : "gray"}>
      {running ? "Running" : "Stopped"}
    </Badge>
  );
}
