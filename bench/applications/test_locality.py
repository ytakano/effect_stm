"""Protocol checks for the extra comparison with the fixed-bond model."""
import copy
import unittest

from .locality import FIELDS, check, jobs, summary
from .records import encode


class LocalityTests(unittest.TestCase):
    def test_schedule(self):
        planned=jobs()
        self.assertEqual(len(planned),750)
        self.assertEqual(len(set(map(encode,planned))),750)
        for job in planned:
            self.assertEqual(job["cpus"],list(range(2,2*job["threads"]+1,2)))
            if job["mode"]=="serial":
                self.assertEqual(job["threads"],1)

    def test_id_and_reference_check(self):
        job = dict(version="original32",mode="serial",sites=65536,threads=1,seed=1,cpus=[2])
        plan = dict(jobs=[job],checksum="plan")
        ref = {(65536,1):(10,5)}
        row = dict(status="ok",job=job,id="plan:0",meter=dict(codes=[0],wall_ns=100,
                   start_raw_ns=42,end_raw_ns=142,rss_kib=50,cpu_us=5),
                   stdout=",".join(FIELDS)+"\n65536,1,1,serial,4000000,10,5,0,0,1,20,21\n")
        self.assertEqual(check(plan,0,row,ref)["total_ns"],21)
        for field,value in (("id","plan:1"),("status","failed"),("job",dict(job,seed=2)),
                            ("stdout",row["stdout"].replace(",10,5,",",11,5,")),
                            ("stdout",row["stdout"].replace("serial","global")),
                            ("stdout",row["stdout"].replace("20,21","20,22")),
                            ("stdout",row["stdout"]*2),("meter",dict(row["meter"],codes=[1]))):
            with self.subTest(field=field), self.assertRaises(ValueError):
                check(plan,0,dict(row,**{field:value}),ref)

    def test_issue_median_ratio_and_paired_ratio_are_distinct(self):
        data=[]
        for mode, times in (("serial",[20,10,40,50,100]), ("distributed",[10,20,80,25,50])):
            for seed, ns in enumerate(times,1):
                data.append(dict(mode=mode,threads=1 if mode=="serial" else 3,version="original32",
                                 sites=65536,seed=seed,wall_ns=ns+50,total_ns=ns,schedule_ns=0,
                                 execute_ns=ns,formed=1,broken=0,conflicts=0,resubmits=0,cpu_us=20,rss_kib=10))
        out = next(d for d in summary(data) if d["mode"]=="distributed")
        self.assertEqual(out["total_issue_ratio"],40/25)
        self.assertEqual(out["total_paired"],2)
        with self.assertRaisesRegex(ValueError,"missing seed"):
            summary(data[:-1])
        with self.assertRaisesRegex(ValueError,"duplicate"):
            summary(data+[copy.copy(data[0])])
