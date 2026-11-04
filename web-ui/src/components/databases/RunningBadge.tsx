import Badge from "../ui/Badge";

export default function RunningBadge({ running }: { running: boolean }) {
  return (
    <Badge tone={running ? "green" : "gray"}>
      <span aria-hidden className={`h-1.5 w-1.5 rounded-full ${running ? "bg-green-500" : "bg-gray-400"}`} />
      {running ? "Running" : "Stopped"}
    </Badge>
  );
}
