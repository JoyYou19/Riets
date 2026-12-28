import type { CheckDatabaseResponse, } from "../../types/database";
import Button from "../ui/Button"
import EmptyState from "../ui/EmptyState";
import Badge from "../ui/Badge";

export default function CheckDB({check, onRepair, db_name}:{check:CheckDatabaseResponse, onRepair: ()=>void,db_name: string}){
    const problems = check.data.problems;
    // const problems=[{problem:"Problem one something something", repairable:true},{problem:"Problem two something something something", repairable:false},{problem:"Problem two something something something", repairable:false}] 
    return (
        <div className="flex flex-col gap-2">
            <label className="flex items-center justify-between">
                <span className=" text-xs font-semibold uppercase tracking-wide text-muted">Problems</span>
                <Button disabled={problems.length==0} onClick={onRepair}>Repair</Button>
            </label>
            {
                problems.length>0 ? (
                <div className="rounded-lg border border-line bg-surface py-1">
                        {problems.map((p, i)=>(
                            <div key={i} className={`flex justify-between items-center px-4 py-3 ${i!=0 ? "border-t border-line" : ""}`}>
                                <span className="text-fg-soft font-mono text-xs">{p.problem}</span>
                                {p.repairable ? 
                                    <Badge tone="green">Repairable</Badge> 
                                :
                                    <Badge tone="red">Irrepairable</Badge>
                                }
                            </div>
                        ))}
                </div>
                ):(
                    <EmptyState title={`No problems found for database ${db_name}.`}></EmptyState>
                )
            }
        </div>
    )
}